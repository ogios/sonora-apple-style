use crate::cover_fade::{LoadedCover, crossfade};
use crate::metrics::snapped;
use crate::motion::{Motion, animates, ease_out_cubic};
use crate::palette::{CoverPalette, of_image};
use crate::skeleton::Skeleton;
use crate::theme::ActiveTheme as _;
use fast_image_resize::images::CroppedImage;
use fast_image_resize::{FilterType, ResizeAlg, ResizeError, ResizeOptions, Resizer};
use futures::AsyncReadExt as _;
use futures::channel::oneshot;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Asset, AssetLogger, Bounds, Context, Corners, Div, ElementId, Entity, Global,
    GlobalElementId, Hsla, ImageCache, ImageCacheError, ImageSource, InspectorElementId,
    Interactivity, LayoutId, ObjectFit, Pixels, Position, RenderImage, Resource, SharedString,
    SharedUri, Style, StyleRefinement, Styled, Task, Window, canvas, div, img, point, px, size,
    svg,
};
use image::{
    AnimationDecoder, DynamicImage, Frame, ImageDecoder, ImageFormat, RgbaImage,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
    imageops,
};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::panic::Location;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

const FILE_PREFIX: &str = "file://";

const FALLBACK_ICON: &str = "icons/music.svg";
pub(crate) const ROUNDED: Pixels = px(4.);
/// How much larger and softer a cover starts as it fades in, settling to its size and focus.
const COVER_SETTLE: f32 = 0.04;
const COVER_BLUR: Pixels = px(6.);
/// Minimum working budget for decoded covers, within the independent byte ceiling.
const CACHE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum decoded bytes held by active, retiring and softened cache entries together.
const CACHE_HARD_BYTES: usize = 32 * 1024 * 1024;
/// A single image leaves room for other covers and their retiring GPU atlas references.
const IMAGE_BYTES: usize = CACHE_HARD_BYTES / 4;
const CACHE_ITEMS: usize = 256;
/// The largest edge a cover is decoded at. It sits above a fullscreen cover on a 5K screen at
/// 2x, so it only ever stops a local original of several thousand pixels from being kept whole.
const MAX_SAMPLE_EDGE: u32 = 4096;
/// The step decode edges are rounded up to. A power of two would decode up to four times
/// the pixels drawn.
const EDGE_STEP: u32 = 64;
/// The edge a cover is decoded at when only its palette is wanted.
const PALETTE_EDGE: u32 = 128;
const GRACE: Duration = Duration::from_secs(5);
const KEEP_ITEMS: usize = 96;
const IDLE: Duration = Duration::from_secs(120);
const ORPHAN: Duration = Duration::from_secs(20);
const SWEEP: Duration = Duration::from_secs(30);
/// How many softened covers are kept. Only the cover waiting on its large art is drawn
/// soft, so two cover the current track and a skip back.
const SOFT_ITEMS: usize = 2;
const SOFT_SIGMA: f32 = 1.6;
/// A softened banner keeps its aspect ratio at this sample width. Resizing before blurring
/// keeps the cached frost small and avoids a paint filter spreading beyond rounded corners.
const SOFT_BANNER_EDGE: u32 = 128;
const BANNER_FRAME_DELAY: Duration = Duration::from_millis(100);
const SMALL_BYTES: usize = 64 * 1024;
const BIG_BYTES: usize = 256 * 1024;
const MAX_PENDING: usize = 8;
/// How many of the `MAX_PENDING` loads a prefetched cover may take, so a cover on screen always
/// finds a free one.
const PREFETCH_PENDING: usize = MAX_PENDING / 2;
/// How far past each edge of a scrolled region rows are laid out unseen so their covers load
/// before they scroll in, as a share of the region's length.
pub const PREFETCH_REACH: f32 = 0.5;
/// How many covers decode at once. A decode holds the whole source image, so this bounds
/// the transient memory, and running decodes on their own threads keeps those buffers in a
/// couple of malloc arenas rather than one per worker thread.
const DECODERS: usize = 2;
/// How long a condemned cover is held before it is dropped. One redraw of every window
/// is all it takes for anything still on screen to ask for its cover again, and that
/// redraw is already on its way when the batch is condemned.
const REPRIEVE: Duration = Duration::from_millis(250);
/// How many cover palettes are kept. Each one is two colours, so the map costs
/// nothing beside the frames, and holding them past an eviction is what keeps a
/// button its colour while its cover is decoded again.
const TINT_ITEMS: usize = 4096;

type ArtworkKey = (Resource, u32);

thread_local! {
    /// Set while `prefetch` lays out rows that will not be drawn.
    static PREFETCHING: Cell<bool> = const { Cell::new(false) };
}

type Job = Box<dyn FnOnce() + Send>;

#[derive(Clone, Hash)]
struct ArtworkSource {
    resource: Resource,
    edge: u32,
}

#[derive(Clone)]
enum ArtworkAssetLoader {}

type ArtworkResourceLoader = AssetLogger<ArtworkAssetLoader>;

/// Reads the encoded bytes of a cover. Nothing holds on to them once the decode has
/// landed, because the HTTP disk cache makes a second read cheap.
fn fetch(
    resource: Resource,
    cx: &App,
) -> impl std::future::Future<Output = Result<Vec<u8>, ImageCacheError>> + Send + 'static {
    let client = cx.http_client();
    let asset_source = cx.asset_source().clone();

    async move {
        match resource {
            Resource::Path(path) => Ok(std::fs::read(path.as_ref())?),
            Resource::Uri(uri) => {
                let mut response = client.get(uri.as_ref(), ().into(), true).await?;
                let mut body = Vec::new();
                response.body_mut().read_to_end(&mut body).await?;
                if !response.status().is_success() {
                    let mut body = String::from_utf8_lossy(&body).into_owned();
                    let first_line = body.lines().next().unwrap_or("").trim_end();
                    body.truncate(first_line.len());
                    return Err(ImageCacheError::BadStatus {
                        uri,
                        status: response.status(),
                        body,
                    });
                }
                Ok(body)
            }
            Resource::Embedded(path) => {
                let Some(data) = asset_source.load(&path)? else {
                    return Err(ImageCacheError::Asset(
                        format!("Embedded resource not found: {path}").into(),
                    ));
                };
                Ok(data.into_owned())
            }
        }
    }
}

/// A decoded cover with the palette sampled from it. The loader samples it on its own
/// thread, so a cover landing mid-scroll costs the frame nothing beyond storing it.
#[derive(Clone)]
struct Decoded {
    image: Arc<RenderImage>,
    palette: CoverPalette,
}

impl Asset for ArtworkAssetLoader {
    type Source = ArtworkSource;
    type Output = Result<Decoded, ImageCacheError>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl std::future::Future<Output = Self::Output> + Send + 'static {
        let svg_renderer = cx.svg_renderer();
        let bytes = fetch(source.resource, cx);

        async move {
            let bytes = bytes.await?;

            let Ok(format) = image::guess_format(&bytes) else {
                let image = svg_renderer.render_single_frame(&bytes, 1.0)?;
                let palette = of_image(&image);
                return Ok(Decoded { image, palette });
            };
            on_decoder(move || {
                let frames = raster_frames(&bytes, format, source.edge)?;
                let image = Arc::new(RenderImage::new(bounded_frames(frames)));
                let palette = of_image(&image);
                Ok(Decoded { image, palette })
            })
            .await
            .unwrap_or_else(|| Err(ImageCacheError::Asset("artwork decoder stopped".into())))
        }
    }
}

/// Runs `decode` on one of the `DECODERS` artwork threads and resolves with its result, or
/// with none when the job died with its thread. A job whose caller stopped waiting is skipped.
fn on_decoder<T: Send + 'static>(
    decode: impl FnOnce() -> T + Send + 'static,
) -> impl std::future::Future<Output = Option<T>> + Send + 'static {
    static QUEUE: OnceLock<mpsc::Sender<Job>> = OnceLock::new();

    let (sender, receiver) = oneshot::channel();
    let job: Job = Box::new(move || {
        if !sender.is_canceled() {
            sender.send(decode()).ok();
        }
    });
    if let Err(mpsc::SendError(job)) = QUEUE.get_or_init(decoders).send(job) {
        job();
    }

    async move { receiver.await.ok() }
}

/// Starts the artwork decode threads and hands back the queue that feeds them. When none
/// could start, the queue refuses every job and `on_decoder` runs it in place.
fn decoders() -> mpsc::Sender<Job> {
    let (sender, receiver) = mpsc::channel::<Job>();
    let receiver = Arc::new(Mutex::new(receiver));
    for index in 0..DECODERS {
        let receiver = receiver.clone();
        let started = std::thread::Builder::new()
            .name(format!("artwork-{index}"))
            .spawn(move || {
                loop {
                    let next = receiver.lock().ok().and_then(|queue| queue.recv().ok());
                    let Some(job) = next else {
                        return;
                    };
                    job();
                }
            });
        if let Err(error) = started {
            log::warn!("artwork: cannot start a decoder: {error}");
        }
    }

    sender
}

fn raster_frames(
    bytes: &[u8],
    format: ImageFormat,
    edge: u32,
) -> Result<Vec<Frame>, ImageCacheError> {
    match format {
        ImageFormat::Gif => animated_frames(GifDecoder::new(Cursor::new(bytes))?, edge),
        ImageFormat::WebP => {
            let mut decoder = WebPDecoder::new(Cursor::new(bytes))?;
            if decoder.has_animation() {
                let _ = decoder.set_background_color(image::Rgba([0, 0, 0, 0]));
                animated_frames(decoder, edge)
            } else {
                static_frame(decoder, edge)
            }
        }
        _ => {
            let decoder =
                image::ImageReader::with_format(Cursor::new(bytes), format).into_decoder()?;
            static_frame(decoder, edge)
        }
    }
}

fn static_frame(mut decoder: impl ImageDecoder, edge: u32) -> Result<Vec<Frame>, ImageCacheError> {
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(vec![Frame::new(artwork_frame(image, edge))])
}

fn animated_frames<'a>(
    decoder: impl AnimationDecoder<'a>,
    edge: u32,
) -> Result<Vec<Frame>, ImageCacheError> {
    let mut frames = Vec::new();
    for frame in decoder.into_frames() {
        match frame {
            Ok(frame) => {
                let delay = frame.delay();
                frames.push(Frame::from_parts(
                    artwork_frame(DynamicImage::ImageRgba8(frame.into_buffer()), edge),
                    0,
                    0,
                    delay,
                ));
            }
            Err(error) => log::debug!("Skipping artwork animation frame: {error}"),
        }
    }
    if frames.is_empty() {
        return Err(ImageCacheError::Asset(
            "Animated artwork contained no decodable frames".into(),
        ));
    }
    Ok(frames)
}

/// Crops a decoded cover to its centre square, scales it down to `edge` and swaps it to
/// BGRA. The scaling happens in the decoder's own pixel format, so an RGB JPEG only grows
/// a fourth channel at the size it is drawn. An image no bigger than `edge`, or any image
/// when `edge` is zero, keeps its size.
fn artwork_frame(image: DynamicImage, edge: u32) -> RgbaImage {
    let (width, height) = (image.width(), image.height());
    let side = width.min(height);
    let image = match edge == 0 || side <= edge {
        true => image,
        false => {
            let square = [(width - side) / 2, (height - side) / 2, side, side];
            let filter = match side > edge.saturating_mul(2) {
                true => FilterType::Hamming,
                false => FilterType::Bilinear,
            };
            scaled(image, square, edge, edge, filter)
        }
    };
    let mut image = image.into_rgba8();
    bgra(&mut image);
    image
}

/// Scales the `crop` of `image`, given as left, top, width and height, to `width` by `height`
/// in the image's own pixel format with the SIMD resizer. Alpha is filtered straight, as
/// `imageops` does, so a translucent cover keeps the colours it had. The filter reads only pixels
/// inside the crop, so the margins cut off a non-square cover never bleed into its edges.
fn scaled(
    image: DynamicImage,
    crop: [u32; 4],
    width: u32,
    height: u32,
    filter: FilterType,
) -> DynamicImage {
    let [left, top, across, down] = crop;
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(filter))
        .use_alpha(false);
    let mut target = DynamicImage::new(width, height, image.color());
    let resized = CroppedImage::new(&image, left, top, across, down)
        .map_err(ResizeError::from)
        .and_then(|view| Resizer::new().resize(&view, &mut target, &options));
    match resized {
        Ok(()) => target,
        Err(error) => {
            log::warn!("artwork: cannot resize a cover: {error}");
            image.crop_imm(left, top, across, down).resize_exact(
                width,
                height,
                imageops::FilterType::Triangle,
            )
        }
    }
}

/// Scales decoded frames together to bound one cached image while preserving its aspect ratio.
fn bounded_frames(frames: Vec<Frame>) -> Vec<Frame> {
    let bytes: usize = frames.iter().map(|frame| frame.buffer().len()).sum();
    if bytes <= IMAGE_BYTES {
        return frames;
    }
    let scale = (IMAGE_BYTES as f64 / bytes as f64).sqrt();
    frames
        .into_iter()
        .take(IMAGE_BYTES / 4)
        .map(|frame| {
            let delay = frame.delay();
            let image = frame.into_buffer();
            let width = (f64::from(image.width()) * scale).floor().max(1.) as u32;
            let height = (f64::from(image.height()) * scale).floor().max(1.) as u32;
            let pixels = (IMAGE_BYTES as f64 * image.len() as f64 / bytes as f64 / 4.)
                .floor()
                .max(1.) as u64;
            let height = height.min(pixels.min(u64::from(u32::MAX)) as u32);
            let width =
                width.min((pixels / u64::from(height)).max(1).min(u64::from(u32::MAX)) as u32);
            Frame::from_parts(
                imageops::resize(&image, width, height, imageops::FilterType::Triangle),
                0,
                0,
                delay,
            )
        })
        .collect()
}

fn bgra(image: &mut RgbaImage) {
    for pixel in image.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
}

struct Cached {
    value: Result<Arc<RenderImage>, ImageCacheError>,
    bytes: usize,
    used: Instant,
}

struct ArtworkCache {
    items: HashMap<ArtworkKey, Cached>,
    /// Covers taken out of `items` and kept alive until the windows have redrawn once. See
    /// `condemn`.
    condemned: HashMap<ArtworkKey, Cached>,
    condemned_soft: Vec<Arc<RenderImage>>,
    condemned_at: Option<Instant>,
    pending: HashMap<ArtworkKey, Instant>,
    soft: HashMap<(Resource, u32), Arc<RenderImage>>,
    /// The palette of every cover decoded this run, kept apart from the frames
    /// so an eviction never costs a button its colour.
    tints: HashMap<Resource, CoverPalette>,
    bytes: usize,
    /// The current window size in bytes, used to size the working budget.
    screen: usize,
    /// Covers drawn before their image was ready, which fade in once it lands, and when each
    /// of those landed, per decode size so a thumbnail cannot consume a banner's fade.
    /// A cover that was ready when first drawn never fades.
    awaited: HashSet<ArtworkKey>,
    landed: HashMap<ArtworkKey, Instant>,
    _sweep: Task<()>,
}

struct Installed(Entity<ArtworkCache>);

impl Global for Installed {}

impl ArtworkCache {
    fn entity(cx: &mut App) -> Entity<Self> {
        if cx.try_global::<Installed>().is_none() {
            let cache = cx.new(|cx| Self {
                items: HashMap::new(),
                condemned: HashMap::new(),
                condemned_soft: Vec::new(),
                condemned_at: None,
                pending: HashMap::new(),
                soft: HashMap::new(),
                tints: HashMap::new(),
                awaited: HashSet::new(),
                landed: HashMap::new(),
                bytes: 0,
                screen: 0,
                _sweep: sweeper(cx),
            });
            cx.set_global(Installed(cache));
        }
        cx.global::<Installed>().0.clone()
    }

    fn insert(
        &mut self,
        resource: ArtworkKey,
        decoded: Result<Decoded, ImageCacheError>,
        cx: &mut App,
    ) -> bool {
        if let Ok(decoded) = &decoded
            && !self.tints.contains_key(&resource.0)
        {
            self.trim_tints();
            self.tints.insert(resource.0.clone(), decoded.palette);
        }
        let value = decoded.map(|decoded| decoded.image);
        let bytes = value.as_ref().map_or(0, |image| image_bytes(image));
        if self.held_bytes().saturating_add(bytes) > CACHE_HARD_BYTES {
            let before = self.condemned.len();
            let mut retiring = 0;
            // Reclaim room for a batch so pending loads can settle between redraws.
            let room = bytes.saturating_mul(MAX_PENDING).min(IMAGE_BYTES);
            while self
                .held_bytes()
                .saturating_sub(retiring)
                .saturating_add(room)
                > CACHE_HARD_BYTES
            {
                let Some((key, _)) = self.oldest() else { break };
                retiring += self.items.get(&key).map_or(0, |cached| cached.bytes);
                self.condemn(&key);
            }
            if self.condemned.len() > before {
                self.condemned_at = Some(Instant::now());
                cx.refresh_windows();
            }
            cx.remove_asset::<ArtworkResourceLoader>(&ArtworkSource {
                resource: resource.0,
                edge: resource.1,
            });
            return false;
        }
        if let Some(previous) = self.items.remove(&resource) {
            self.bytes = self.bytes.saturating_sub(previous.bytes);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.items.insert(
            resource,
            Cached {
                value,
                bytes,
                used: Instant::now(),
            },
        );

        self.trim(cx);
        true
    }

    /// Counts every decoded image still retained through a redraw, including softened copies.
    fn held_bytes(&self) -> usize {
        self.bytes
            + self
                .condemned
                .values()
                .map(|cached| cached.bytes)
                .sum::<usize>()
            + self
                .soft
                .values()
                .chain(&self.condemned_soft)
                .map(|image| image_bytes(image))
                .sum::<usize>()
    }

    /// Drops the palettes of covers no longer held, once the map has grown past
    /// its cap. Scrolling through more art than that pays one pass.
    fn trim_tints(&mut self) {
        if self.tints.len() < TINT_ITEMS {
            return;
        }
        let live = &self.items;
        self.tints
            .retain(|resource, _| live.keys().any(|key| &key.0 == resource));
    }

    fn oldest(&self) -> Option<(ArtworkKey, Instant)> {
        self.items
            .iter()
            .min_by_key(|(_, cached)| cached.used)
            .map(|(resource, cached)| (resource.clone(), cached.used))
    }

    /// Takes a cover out of the cache without dropping it. Dropping one frees its tile in
    /// the GPU atlas, and a view whose layout was cached redraws from the primitives it
    /// recorded last frame, so a cover still shown there would be painted with whatever art
    /// took its tile over. A condemned cover keeps its frames until `flush`, and `load_at`
    /// takes it back the moment anything asks for it again.
    fn condemn(&mut self, resource: &ArtworkKey) {
        let Some(cached) = self.items.remove(resource) else {
            return;
        };
        self.bytes = self.bytes.saturating_sub(cached.bytes);
        self.condemned.insert(resource.clone(), cached);
    }

    /// Sizes the working budget from the current viewport within the byte ceiling.
    fn budget(&self) -> usize {
        let reach = (self.screen as f32 * PREFETCH_REACH * 2.) as usize;
        CACHE_BYTES
            .max(self.screen.saturating_add(reach))
            .min(CACHE_HARD_BYTES)
    }

    /// Condemns the least recently drawn covers until the cache is back inside its budget,
    /// then asks every window to redraw. The redraw is what makes the condemned batch safe
    /// to drop: it rebuilds every cached view, so nothing is replayed from last frame's
    /// primitives and everything still on screen asks for its cover again.
    fn trim(&mut self, cx: &mut App) {
        let budget = self.budget();
        if self.bytes <= (budget + budget / 2).min(CACHE_HARD_BYTES)
            && self.items.len() <= CACHE_ITEMS
        {
            return;
        }
        let before = self.condemned.len();
        while self.items.len() > 1 && (self.bytes > budget || self.items.len() > CACHE_ITEMS) {
            let Some((resource, _)) = self.oldest() else {
                break;
            };
            self.condemn(&resource);
        }
        if self.condemned.len() > before {
            self.condemned_at = Some(Instant::now());
            cx.refresh_windows();
        }
    }

    /// Drops every cover still condemned once the redraw that `trim` asked for has been and
    /// gone. Whatever is left here was on no screen through a full rebuild of every view.
    fn flush(&mut self, cx: &mut App) {
        if self.condemned_at.is_none_or(|at| at.elapsed() < REPRIEVE) {
            return;
        }
        self.condemned_at = None;
        for (resource, cached) in std::mem::take(&mut self.condemned) {
            cx.remove_asset::<ArtworkResourceLoader>(&ArtworkSource {
                resource: resource.0.clone(),
                edge: resource.1,
            });
            if let Ok(image) = cached.value {
                cx.drop_image(image, None);
            }
        }
        for image in std::mem::take(&mut self.condemned_soft) {
            cx.drop_image(image, None);
        }
        cx.refresh_windows();
    }

    fn prepared(&self, resource: &Resource, edge: u32, soft: bool) -> Option<Arc<RenderImage>> {
        match soft {
            true => self.soft.get(&(resource.clone(), edge)).cloned(),
            false => None,
        }
    }

    fn prepare(
        &mut self,
        resource: &Resource,
        edge: u32,
        soft: bool,
        image: Arc<RenderImage>,
        cx: &mut App,
    ) -> Arc<RenderImage> {
        if !soft {
            return image;
        }

        let key = (resource.clone(), edge);
        if let Some(found) = self.soft.get(&key) {
            return found.clone();
        }
        if self.soft.len() >= SOFT_ITEMS {
            self.condemned_soft
                .extend(self.soft.drain().map(|(_, image)| image));
            self.condemned_at = Some(Instant::now());
            cx.refresh_windows();
        }
        let Some(softened) = blurred(&image, edge == 0) else {
            return image;
        };
        if self.held_bytes().saturating_add(image_bytes(&softened)) > CACHE_HARD_BYTES {
            return image;
        }
        self.soft.insert(key, softened.clone());
        softened
    }

    fn sweep(&mut self, cx: &mut App) {
        let held = self.items.len();
        let abandoned: Vec<ArtworkKey> = self
            .pending
            .iter()
            .filter(|(_, started)| started.elapsed() > ORPHAN)
            .map(|(resource, _)| resource.clone())
            .collect();

        for resource in &abandoned {
            self.pending.remove(resource);
            cx.remove_asset::<ArtworkResourceLoader>(&ArtworkSource {
                resource: resource.0.clone(),
                edge: resource.1,
            });
        }

        let mut ages: Vec<(ArtworkKey, Instant, usize)> = self
            .items
            .iter()
            .map(|(resource, cached)| (resource.clone(), cached.used, cached.bytes))
            .collect();
        ages.sort_unstable_by_key(|(_, used, _)| *used);

        let idle = ages
            .iter()
            .filter(|(_, used, _)| used.elapsed() > IDLE)
            .count();
        let protected = ages.len().saturating_sub(KEEP_ITEMS);
        let budget = self.budget();
        let mut bytes = self.bytes;
        let mut stale = Vec::new();

        for (index, (resource, used, size)) in ages.iter().enumerate() {
            if bytes <= budget && (index >= protected || used.elapsed() <= GRACE) {
                break;
            }
            if bytes <= budget && used.elapsed() <= IDLE {
                break;
            }
            stale.push(resource.clone());
            bytes = bytes.saturating_sub(*size);
        }

        for resource in &stale {
            self.condemn(resource);
        }
        if !stale.is_empty() {
            self.condemned_at = Some(Instant::now());
            cx.refresh_windows();
        }

        let tiny = self.count(..SMALL_BYTES);
        let small = self.count(SMALL_BYTES..BIG_BYTES);
        let big = self.count(BIG_BYTES..);

        log::debug!(
            "artwork: {} held / {} KiB, dropped {}, idle {idle}, abandoned {}, waiting {}, sizes {tiny}/{small}/{big}",
            self.items.len(),
            self.bytes / 1024,
            held - self.items.len(),
            abandoned.len(),
            self.pending.len()
        );
    }

    fn count(&self, range: impl std::ops::RangeBounds<usize>) -> usize {
        self.items
            .values()
            .filter(|cached| range.contains(&cached.bytes))
            .count()
    }
}

/// Releases condemned covers as their reprieve runs out and sweeps the cache on its own
/// slower clock. The two share one timer because a tick that finds nothing to release costs
/// a look at an empty map.
fn sweeper(cx: &mut Context<ArtworkCache>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        let mut swept = Instant::now();
        loop {
            cx.background_executor().timer(REPRIEVE).await;
            let due = swept.elapsed() >= SWEEP;
            let alive = this.update(cx, |this, cx| {
                this.flush(cx);
                if due {
                    this.sweep(cx);
                }
            });
            if alive.is_err() {
                return;
            }
            if due {
                swept = Instant::now();
            }
        }
    })
}

impl ImageCache for ArtworkCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.load_at(resource, 0, window, cx)
    }
}

impl ArtworkCache {
    fn reap_pending(&mut self, window: &mut Window, cx: &mut App) {
        let pending: Vec<ArtworkKey> = self.pending.keys().cloned().collect();
        for key in pending {
            if self.condemned_at.is_some() {
                break;
            }
            let source = ArtworkSource {
                resource: key.0.clone(),
                edge: key.1,
            };
            let Some(value) = window.use_asset::<ArtworkResourceLoader>(&source, cx) else {
                continue;
            };
            self.pending.remove(&key);
            self.insert(key, value, cx);
        }
    }

    fn load_at(
        &mut self,
        resource: &Resource,
        edge: u32,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let viewport = window.viewport_size();
        let scale = window.scale_factor();
        let screen =
            (viewport.width.as_f32() * viewport.height.as_f32() * scale * scale) as usize * 4;
        if self.screen != screen {
            self.screen = screen;
            self.trim(cx);
        }
        let key = (resource.clone(), edge);
        if let Some(cached) = self.items.get_mut(&key) {
            cached.used = Instant::now();
            return Some(cached.value.clone());
        }
        // Still on screen after all, so it goes back in the cache rather than being dropped.
        if let Some(mut cached) = self.condemned.remove(&key) {
            cached.used = Instant::now();
            let value = cached.value.clone();
            self.bytes = self.bytes.saturating_add(cached.bytes);
            self.items.insert(key, cached);
            return Some(value);
        }
        // Retirement holds the pixels through a redraw. Loading more during that interval
        // would decode images that cannot be admitted and keep postponing the release.
        if self.condemned_at.is_some() {
            return None;
        }
        let room = match PREFETCHING.get() {
            true => PREFETCH_PENDING,
            false => MAX_PENDING,
        };
        if !self.pending.contains_key(&key) && self.pending.len() >= room {
            self.reap_pending(window, cx);
            if self.condemned_at.is_some() || self.pending.len() >= room {
                return None;
            }
        }

        let source = ArtworkSource {
            resource: resource.clone(),
            edge,
        };
        let Some(value) = window.use_asset::<ArtworkResourceLoader>(&source, cx) else {
            self.pending.insert(key, Instant::now());
            return None;
        };

        let image = value.clone().map(|decoded| decoded.image);
        self.pending.remove(&key);
        match self.insert(key, value, cx) {
            true => Some(image),
            false => None,
        }
    }

    /// Keeps a transitioning cover accounted for and available until its layer is released.
    fn retain_cover(&mut self, key: &ArtworkKey) {
        if let Some(cached) = self.items.get_mut(key) {
            cached.used = Instant::now();
        } else if let Some(mut cached) = self.condemned.remove(key) {
            cached.used = Instant::now();
            self.bytes = self.bytes.saturating_add(cached.bytes);
            self.items.insert(key.clone(), cached);
        }
    }

    /// Notes that a cover is on screen ahead of its image, so it fades in once it lands.
    fn await_cover(&mut self, resource: &Resource, edge: u32) {
        self.awaited.insert((resource.clone(), edge));
    }

    /// When an awaited cover landed, while its fade of `span` still runs. The first draw after
    /// it lands starts the clock, and the entry goes once the fade is over.
    fn landing(&mut self, resource: &Resource, edge: u32, span: Duration) -> Option<Instant> {
        let key = (resource.clone(), edge);
        if self.awaited.remove(&key) {
            self.landed.insert(key.clone(), Instant::now());
        }
        let at = *self.landed.get(&key)?;
        if at.elapsed() >= span {
            self.landed.remove(&key);
            return None;
        }
        Some(at)
    }

    fn holds(&self, resource: &Resource, edge: u32, soft: bool) -> bool {
        let key = (resource.clone(), edge);
        if self.items.contains_key(&key) || self.condemned.contains_key(&key) {
            return true;
        }
        match soft {
            true => self.soft.contains_key(&key),
            false => self.items.iter().any(|((held, size), cached)| {
                held == resource && *size >= edge / 2 && cached.value.is_ok()
            }),
        }
    }

    /// The largest decode the cache holds of the same cover at no less than half of `edge`, to
    /// draw while the one at `edge` loads. A resize that moves a cover to the next edge step
    /// keeps it on screen instead of flashing the skeleton.
    fn stand_in(&mut self, resource: &Resource, edge: u32) -> Option<Arc<RenderImage>> {
        let (_, cached) = self
            .items
            .iter_mut()
            .filter(|((held, size), cached)| {
                held == resource && *size >= edge / 2 && cached.value.is_ok()
            })
            .max_by_key(|((_, size), _)| *size)?;
        cached.used = Instant::now();
        cached.value.clone().ok()
    }
}

fn blurred(image: &RenderImage, banner: bool) -> Option<Arc<RenderImage>> {
    let frames: Vec<Frame> = (0..image.frame_count())
        .filter_map(|index| {
            let size = image.size(index);
            let width = size.width.0.max(0) as u32;
            let height = size.height.0.max(0) as u32;
            let bytes = image.as_bytes(index)?.to_vec();
            let whole = RgbaImage::from_raw(width, height, bytes)?;
            let whole = match banner && width > SOFT_BANNER_EDGE {
                true => imageops::resize(
                    &whole,
                    SOFT_BANNER_EDGE,
                    (height as f32 * SOFT_BANNER_EDGE as f32 / width as f32)
                        .round()
                        .max(1.) as u32,
                    imageops::FilterType::Triangle,
                ),
                false => whole,
            };

            Some(Frame::from_parts(
                imageops::fast_blur(&whole, SOFT_SIGMA),
                0,
                0,
                image.delay(index),
            ))
        })
        .collect();
    if frames.len() != image.frame_count() {
        log::warn!("artwork: cannot soften an image");
        return None;
    }

    Some(Arc::new(RenderImage::new(frames)))
}

/// The edge a cover drawn at `size` is decoded at: its physical size rounded up to the next
/// `EDGE_STEP`, so nearby sizes share one decode, and never past `MAX_SAMPLE_EDGE`.
fn sample_edge(size: Pixels, window: &Window) -> u32 {
    let physical = ((size / px(1.)) * window.scale_factor()).ceil().max(1.) as u32;
    physical.next_multiple_of(EDGE_STEP).min(MAX_SAMPLE_EDGE)
}

pub(crate) fn resource(url: impl Into<SharedString>) -> Resource {
    let url = url.into();
    match url.strip_prefix(FILE_PREFIX) {
        Some(path) => Resource::Path(Arc::from(Path::new(path))),
        None => Resource::Uri(SharedUri::from(url)),
    }
}

/// The palette of a cover the artwork cache has already decoded, or none while
/// it has not been drawn yet. Nothing is decoded here, so the colours land on
/// the frame the cover appears and never before it.
pub fn cover_palette(url: &str, cx: &App) -> Option<CoverPalette> {
    let installed = cx.try_global::<Installed>()?;
    let resource = resource(url.to_owned());

    installed.0.read(cx).tints.get(&resource).copied()
}

/// The palette of the cover at `url` without keeping its pixels. A cover the cache has
/// drawn answers from its stored palette, and any other is decoded at `PALETTE_EDGE`,
/// which is plenty for a hue count and costs a fraction of the full-size frame.
pub(crate) fn sample_palette(url: SharedString, cx: &mut App) -> Task<CoverPalette> {
    if let Some(palette) = cover_palette(&url, cx) {
        return Task::ready(palette);
    }
    let load = ArtworkAssetLoader::load(
        ArtworkSource {
            resource: resource(url),
            edge: PALETTE_EDGE,
        },
        cx,
    );

    cx.background_spawn(async move {
        load.await
            .map(|decoded| decoded.palette)
            .unwrap_or_default()
    })
}

pub fn artwork_usage(cx: &App) -> Option<(usize, usize)> {
    let installed = cx.try_global::<Installed>()?;
    let cache = installed.0.read(cx);
    Some((
        cache.items.len() + cache.condemned.len() + cache.soft.len() + cache.condemned_soft.len(),
        cache.held_bytes(),
    ))
}

/// Lays out `element` without drawing it, so the covers inside start loading before it
/// scrolls into view. Those loads take at most `PREFETCH_PENDING` of the slots, so a cover
/// already on screen never waits behind one that is not.
pub fn prefetch(mut element: AnyElement, window: &mut Window, cx: &mut App) {
    let outer = PREFETCHING.replace(true);
    element.request_layout(window, cx);
    PREFETCHING.set(outer);
}

/// Rows just past the edge of a list, laid out with `prefetch` while the list is, so their
/// covers are loading when they scroll in. It takes no room and draws nothing.
pub struct Prefetch {
    rows: Vec<AnyElement>,
}

impl Prefetch {
    pub fn new(rows: impl IntoIterator<Item = AnyElement>) -> Self {
        Self {
            rows: rows.into_iter().collect(),
        }
    }
}

impl Element for Prefetch {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        for row in self.rows.drain(..) {
            prefetch(row, window, cx);
        }
        let style = Style {
            position: Position::Absolute,
            ..Style::default()
        };

        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }
}

fn image_bytes(image: &RenderImage) -> usize {
    (0..image.frame_count())
        .filter_map(|frame| image.as_bytes(frame))
        .fold(0, |bytes, frame| bytes.saturating_add(frame.len()))
}

#[derive(IntoElement)]
pub struct Avatar {
    art: Artwork,
}

impl Avatar {
    #[track_caller]
    pub fn new(url: Option<impl Into<SharedString>>) -> Self {
        Self {
            art: Artwork::new(url).circle().flex_none(),
        }
    }

    pub fn size(mut self, size: Pixels) -> Self {
        self.art = self.art.size(size);
        self
    }
}

impl Styled for Avatar {
    fn style(&mut self) -> &mut StyleRefinement {
        self.art.style()
    }
}

impl RenderOnce for Avatar {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        self.art
    }
}

#[derive(IntoElement)]
pub struct Artwork {
    url: Option<SharedString>,
    transition: Option<ElementId>,
    upgrade: Option<SharedString>,
    size: Pixels,
    circle: bool,
    radius: Option<Pixels>,
    fallback: SharedString,
    accent: bool,
    soft: bool,
    overlay: bool,
    interactivity: Interactivity,
}

impl Artwork {
    #[track_caller]
    pub fn new(url: Option<impl Into<SharedString>>) -> Self {
        Self {
            url: url.map(Into::into),
            transition: None,
            upgrade: None,
            size: px(28.),
            circle: false,
            radius: None,
            soft: false,
            overlay: false,
            fallback: FALLBACK_ICON.into(),
            accent: false,
            interactivity: Interactivity::new(),
        }
    }

    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    /// Retains the decoded cover at `id` until its replacement is ready, then fades it in
    /// from slightly enlarged and blurred. Keep the same id for one place showing covers.
    pub fn transition(mut self, id: impl Into<ElementId>) -> Self {
        self.transition = Some(id.into());
        self
    }

    /// Supplies a higher-resolution picture for a transitioning cover. It replaces the
    /// decoded picture when ready without starting another entrance.
    pub fn upgrade(mut self, url: Option<impl Into<SharedString>>) -> Self {
        self.upgrade = url.map(Into::into);
        self
    }

    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.interactivity.element_id = Some(id.into());
        self
    }

    pub fn circle(mut self) -> Self {
        self.circle = true;
        self
    }

    pub fn corner_radius(mut self, radius: Pixels) -> Self {
        self.radius = Some(radius);
        self
    }

    pub fn fallback(mut self, icon: impl Into<SharedString>) -> Self {
        self.fallback = icon.into();
        self
    }

    pub fn soft(mut self, soft: bool) -> Self {
        self.soft = soft;
        self
    }

    /// Draws nothing while the image loads or after it fails, for a cover stacked over another
    /// that already shows, so neither the skeleton nor the placeholder hides it.
    pub fn overlay(mut self) -> Self {
        self.overlay = true;
        self
    }

    pub fn accent(mut self) -> Self {
        self.accent = true;
        self
    }
}

impl Styled for Artwork {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for Artwork {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl RenderOnce for Artwork {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            url,
            transition,
            upgrade,
            size,
            circle,
            radius,
            fallback,
            accent,
            soft,
            overlay,
            interactivity,
        } = self;
        let theme = *cx.theme();
        let muted = theme.muted_foreground;
        let glyph = match accent {
            true => theme.tint.unwrap_or(theme.primary),
            false => muted.opacity(0.5),
        };
        let size = snapped(size, window);
        let rounded = match (circle, radius) {
            (true, _) => size / 2.,
            (false, Some(radius)) => radius,
            (false, None) => cx.theme().radius.min(ROUNDED),
        };
        let placeholder = {
            let fallback = fallback.clone();
            move || match overlay {
                true => div().size(size).into_any_element(),
                false => blank(size, rounded, muted, glyph, fallback.clone()).into_any_element(),
            }
        };

        match url {
            Some(url) => {
                let cache = ArtworkCache::entity(cx);
                let resource = resource(url.clone());
                let edge = sample_edge(size, window);
                if PREFETCHING.get() {
                    cache.update(cx, |cache, cx| cache.load_at(&resource, edge, window, cx));
                    return div().size(size).into_any_element();
                }
                if let Some(id) = transition {
                    let upgraded = upgrade.and_then(|url| {
                        let key = (self::resource(url), edge);
                        cache
                            .update(cx, |cache, cx| cache.load_at(&key.0, key.1, window, cx))
                            .and_then(Result::ok)
                            .map(|image| LoadedCover {
                                key,
                                image,
                                upgraded: true,
                            })
                    });
                    let loaded = match upgraded.is_some() {
                        true => None,
                        false => {
                            cache.update(cx, |cache, cx| cache.load_at(&resource, edge, window, cx))
                        }
                    };
                    let waiting = upgraded.is_none() && loaded.is_none();
                    let ready = upgraded.or_else(|| {
                        loaded.and_then(Result::ok).map(|image| LoadedCover {
                            key: (resource.clone(), edge),
                            image,
                            upgraded: false,
                        })
                    });
                    let frame = crossfade(id, url, ready, window, cx);
                    if let Some(frame) = &frame {
                        cache.update(cx, |cache, _| {
                            cache.retain_cover(&frame.shown.key);
                            if let Some(previous) = &frame.previous {
                                cache.retain_cover(&previous.key);
                            }
                        });
                    }
                    let content = match frame {
                        Some(frame) => div()
                            .relative()
                            .size(size)
                            .when(
                                frame.previous.is_none() && frame.progress.is_some(),
                                |this| {
                                    this.child(
                                        Skeleton::new()
                                            .absolute()
                                            .inset_0()
                                            .size(size)
                                            .rounded(rounded),
                                    )
                                },
                            )
                            .when_some(frame.previous, |this, previous| {
                                this.child(
                                    img(previous.image)
                                        .absolute()
                                        .inset_0()
                                        .size(size)
                                        .object_fit(ObjectFit::Cover)
                                        .rounded(rounded),
                                )
                            })
                            .child(
                                img(frame.shown.image)
                                    .size(size)
                                    .object_fit(ObjectFit::Cover)
                                    .rounded(rounded)
                                    .when_some(frame.progress, |img, shown| {
                                        img.opacity(shown)
                                            .layer_scale(1. + COVER_SETTLE * (1. - shown))
                                            .blur(COVER_BLUR * (1. - shown))
                                    }),
                            )
                            .into_any_element(),
                        None => match waiting {
                            true => Skeleton::new()
                                .size(size)
                                .rounded(rounded)
                                .into_any_element(),
                            false => placeholder(),
                        },
                    };
                    return refined(
                        div()
                            .relative()
                            .size(size)
                            .rounded(rounded)
                            .overflow_hidden()
                            .child(content),
                        interactivity,
                    )
                    .into_any_element();
                }
                // Drawn at once rather than after `img`'s loading delay, and under the cover,
                // so a cover that lands mid-pulse simply covers it.
                let waiting = !overlay && !cache.read(cx).holds(&resource, edge, soft);
                // A cover that arrives while it is on screen fades in over its skeleton,
                // settling from a touch large and soft to sharp, rather than snapping in.
                let span = Motion::Slow.span();
                let landed = match (waiting, animates(cx) && !overlay) {
                    (true, true) => {
                        cache.update(cx, |cache, _| cache.await_cover(&resource, edge));
                        None
                    }
                    (false, true) => {
                        cache.update(cx, |cache, _| cache.landing(&resource, edge, span))
                    }
                    (_, false) => None,
                };
                let shown = landed.map(|at| {
                    // Cached parent views must rebuild the image's changing opacity.
                    window.on_next_frame(|window, _| window.refresh());
                    ease_out_cubic(at.elapsed().as_secs_f32() / span.as_secs_f32())
                });
                let source = ImageSource::Custom(Arc::new({
                    let cache = cache.clone();
                    move |window, cx| {
                        if let Some(prepared) =
                            cache.update(cx, |cache, _| cache.prepared(&resource, edge, soft))
                        {
                            return Some(Ok(prepared));
                        }
                        let Some(loaded) = cache
                            .update(cx, |cache, cx| cache.load_at(&resource, edge, window, cx))
                        else {
                            return match soft {
                                true => None,
                                false => cache
                                    .update(cx, |cache, _| cache.stand_in(&resource, edge))
                                    .map(Ok),
                            };
                        };
                        let loaded = loaded.map(|image| {
                            cache.update(cx, |cache, cx| {
                                cache.prepare(&resource, edge, soft, image, cx)
                            })
                        });
                        Some(loaded)
                    }
                }));
                refined(
                    div()
                        .relative()
                        .size(size)
                        .when(waiting || shown.is_some(), |this| {
                            this.child(
                                Skeleton::new()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size(size)
                                    .rounded(rounded),
                            )
                        })
                        .child(
                            img(source)
                                .image_cache(&cache)
                                .size(size)
                                .object_fit(ObjectFit::Cover)
                                .rounded(rounded)
                                .when_some(shown, |img, shown| {
                                    img.opacity(shown)
                                        .layer_scale(1. + COVER_SETTLE * (1. - shown))
                                        .blur(COVER_BLUR * (1. - shown))
                                })
                                .with_fallback(placeholder),
                        ),
                    interactivity,
                )
                .into_any_element()
            }
            None => refined(blank(size, rounded, muted, glyph, fallback), interactivity)
                .into_any_element(),
        }
    }
}

/// A picture laid like a cover over a box of any shape, at its own proportions rather than
/// cropped to a square first: it fills the box and is cut where it runs over. Side to side
/// the cut is even; top to bottom `focus` of it comes from above. For an artist's header
/// picture, which is often far wider than it is tall. It is decoded at its full size, so it
/// suits one large picture on a page rather than a grid of them.
#[derive(IntoElement)]
pub struct Banner {
    url: Option<SharedString>,
    width: Pixels,
    height: Pixels,
    focus: f32,
    smear: Option<(Pixels, Pixels)>,
    sheet: bool,
    soft: bool,
}

impl Banner {
    pub fn new(url: Option<impl Into<SharedString>>, width: Pixels, height: Pixels) -> Self {
        Self {
            url: url.map(Into::into),
            width,
            height,
            focus: 0.5,
            smear: None,
            sheet: false,
            soft: false,
        }
    }

    /// Clips the visible picture to the Liquid Glass sheet, keeping corners fixed on scroll.
    pub fn sheet(mut self) -> Self {
        self.sheet = true;
        self
    }

    /// Uses the artwork cache's softened picture instead of a blur filter around the element.
    pub fn soft(mut self) -> Self {
        self.soft = true;
        self
    }

    /// Draws only the bottom `strip` of the picture as it would be laid in its box, stretched
    /// top to bottom over a box `reach` high, so the picture's own colours run on below it.
    pub fn smear(mut self, strip: Pixels, reach: Pixels) -> Self {
        self.smear = Some((strip.max(px(1.)), reach));
        self
    }

    /// The share of a top-to-bottom cut taken from above the picture's subject.
    pub fn focus(mut self, focus: f32) -> Self {
        self.focus = focus.clamp(0., 1.);
        self
    }
}

impl RenderOnce for Banner {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            url,
            width,
            height,
            focus,
            smear,
            sheet,
            soft,
        } = self;
        let shown = smear.map_or(height, |(_, reach)| reach);
        let frame = div().flex_none().w(width).h(shown);
        let Some(url) = url else {
            return frame;
        };
        let cache = ArtworkCache::entity(cx);
        let started = *window
            .use_keyed_state(
                (ElementId::Name("banner".into()), url.clone()),
                cx,
                |_, _| Instant::now(),
            )
            .read(cx);
        let resource = resource(url);
        let radius = crate::glass::sheet_radius(cx);
        let image = cache
            .update(cx, |cache, cx| cache.load_at(&resource, 0, window, cx))
            .and_then(Result::ok);
        let Some(image) = image else {
            if animates(cx) {
                cache.update(cx, |cache, _| cache.await_cover(&resource, 0));
            }
            return frame;
        };
        // The sharp picture, frost and stretched colours share the cover's landing clock,
        // so every layer fades together after the bytes arrive, even for a still image.
        let span = Motion::Slow.span();
        let landed = animates(cx)
            .then(|| cache.update(cx, |cache, _| cache.landing(&resource, 0, span)))
            .flatten();
        let opacity = landed.map_or(1., |at| {
            window.on_next_frame(|window, _| window.refresh());
            ease_out_cubic(at.elapsed().as_secs_f32() / span.as_secs_f32())
        });
        frame.opacity(opacity).child(
            canvas(
                move |_, _, cx| {
                    cache.update(cx, |cache, cx| cache.prepare(&resource, 0, soft, image, cx))
                },
                move |bounds, image: Arc<RenderImage>, window, cx| {
                    if image.frame_count() == 0 {
                        return;
                    }
                    let index = banner_frame(&image, started, window, cx);
                    let natural = image.size(index);
                    let (wide, high) = (px(natural.width.0 as f32), px(natural.height.0 as f32));
                    if wide <= Pixels::ZERO || high <= Pixels::ZERO {
                        return;
                    }
                    let scale = (width / wide).max(height / high);
                    let (drawn_wide, drawn_high) = (wide * scale, high * scale);
                    let lead = (height - drawn_high) * focus;
                    let (top, high) = match smear {
                        Some((strip, reach)) => {
                            let stretch = reach / strip;
                            ((lead - (height - strip)) * stretch, drawn_high * stretch)
                        }
                        None => (lead, drawn_high),
                    };
                    let viewport = window.content_mask().bounds;
                    let visible = bounds.intersect(&viewport);
                    if visible.is_empty() {
                        return;
                    }
                    let corners = match sheet {
                        true => crate::glass::sheet_corners(visible, viewport, radius),
                        false => Corners::default(),
                    };
                    let image_bounds = Bounds::new(
                        point(
                            bounds.left() + (width - drawn_wide) / 2.,
                            bounds.top() + top,
                        ),
                        size(drawn_wide, high),
                    );
                    if let Err(error) =
                        window.paint_image(visible, image_bounds, corners, image, index, false)
                    {
                        log::warn!("artwork: cannot paint banner: {error:#}");
                    }
                },
            )
            .size_full(),
        )
    }
}

/// Picks a banner's animated frame without changing its crop as the frame advances.
fn banner_frame(image: &RenderImage, started: Instant, window: &mut Window, cx: &App) -> usize {
    if image.frame_count() <= 1 || !window.is_window_active() || !animates(cx) {
        return 0;
    }
    let delay = |index| {
        let delay = Duration::from(image.delay(index));
        match delay.is_zero() {
            true => BANNER_FRAME_DELAY,
            false => delay,
        }
    };
    let duration: Duration = (0..image.frame_count()).map(delay).sum();
    let mut elapsed = started.elapsed().as_nanos() % duration.as_nanos();
    window.request_animation_frame();
    for index in 0..image.frame_count() {
        let delay = delay(index).as_nanos();
        if elapsed < delay {
            return index;
        }
        elapsed -= delay;
    }
    0
}

fn refined<T: Styled + InteractiveElement>(mut element: T, mut caller: Interactivity) -> T {
    let mut style = std::mem::take(element.style());
    style.refine(&caller.base_style);
    caller.base_style = style;
    *element.interactivity() = caller;
    element
}

fn blank(size: Pixels, rounded: Pixels, muted: Hsla, glyph: Hsla, fallback: SharedString) -> Div {
    div()
        .size(size)
        .rounded(rounded)
        .bg(muted.opacity(0.12))
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(icons::path(fallback))
                .size(size * 0.46)
                .text_color(glyph),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Delay, Rgba, codecs::gif::GifEncoder};

    #[test]
    fn artwork_loader_targets_the_requested_edge() {
        let image = RgbaImage::from_pixel(240, 120, Rgba([20, 40, 60, 255]));
        let frame = artwork_frame(DynamicImage::ImageRgba8(image), 64);

        assert_eq!(frame.width(), 64);
        assert_eq!(frame.height(), 64);
    }

    #[test]
    fn artwork_loader_preserves_animated_frames() {
        let mut bytes = Vec::new();
        GifEncoder::new(&mut bytes)
            .encode_frames([
                Frame::from_parts(
                    RgbaImage::from_pixel(120, 120, Rgba([20, 40, 60, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(80, 1),
                ),
                Frame::from_parts(
                    RgbaImage::from_pixel(120, 120, Rgba([80, 100, 120, 255])),
                    0,
                    0,
                    Delay::from_numer_denom_ms(120, 1),
                ),
            ])
            .unwrap();

        let frames = raster_frames(&bytes, ImageFormat::Gif, 64).unwrap();

        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].buffer().dimensions(), (64, 64));
        assert_eq!(frames[0].delay(), Delay::from_numer_denom_ms(80, 1));
        assert_eq!(frames[1].delay(), Delay::from_numer_denom_ms(120, 1));
    }
}
