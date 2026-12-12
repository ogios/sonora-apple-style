//! Reads an album, artist or playlist page while the pointer rests on a link to it, so a press
//! opens the page from what was already read.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gpui::{App, Context, Entity, Task};
use tokio::task::AbortHandle;

use crate::{Io, Network, Session, SessionEvent, Sonora};

/// How long the pointer rests on a link before its page is read. A pointer passing over a row of
/// cards on its way somewhere else stays on each for less.
const DWELL: Duration = Duration::from_millis(180);
/// How many pages are read ahead within [`WINDOW`], so sweeping the pointer over a page of links
/// spends a bounded share of the provider's request budget.
const BUDGET: usize = 30;
const WINDOW: Duration = Duration::from_secs(60);
/// The most rows a playlist may say it has and still be read ahead, since the whole of it is
/// read and some providers list it a hundred rows a request.
const ROWS: u32 = 500;

/// A page a link opens, as the pointer resting on the link names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Peek {
    Album(String),
    Artist(String),
    /// A playlist and how many rows it says it has, `0` when the link does not know.
    Playlist(String, u32),
}

/// Reads ahead the page of the link the pointer rests on, one page at a time and only on a
/// provider that says the kind of page is cheap. Nothing it reads is shown or reported: the
/// catalog keeps it, and the page that opens next takes it from there.
pub struct Ahead {
    session: Entity<Session>,
    io: Io,
    /// The page the pointer rests on, while it waits out the dwell.
    resting: Option<(Peek, Task<()>)>,
    /// The read on its way. It runs to its end, since a page that opened meanwhile waits on the
    /// same read in the catalog.
    reading: Option<Reading>,
    /// The page the pointer rested on while another was read, read as soon as that one ends.
    next: Option<Peek>,
    /// When each read within the last [`WINDOW`] started, oldest first.
    spent: VecDeque<Instant>,
}

/// A read ahead on its way: the page, the read itself and the task that hears it end.
struct Reading {
    peek: Peek,
    read: AbortHandle,
    _heard: Task<()>,
}

impl Peek {
    fn id(&self) -> &str {
        match self {
            Peek::Album(id) | Peek::Artist(id) | Peek::Playlist(id, _) => id,
        }
    }
}

impl Ahead {
    pub fn new(session: Entity<Session>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&session, |this, _, event: &SessionEvent, _| {
            if matches!(event, SessionEvent::SignedOut | SessionEvent::WentOffline) {
                this.stop();
            }
        })
        .detach();
        Self {
            session,
            io: Io::global(cx),
            resting: None,
            reading: None,
            next: None,
            spent: VecDeque::new(),
        }
    }

    /// The app's one reader ahead.
    pub fn global(cx: &App) -> Entity<Self> {
        Sonora::global(cx).ahead.clone()
    }

    /// Waits for a stationary pointer. Leaving cancels a queued read, but a read
    /// already in progress can be shared with a click through the catalog.
    pub fn rest(&mut self, peek: Peek, hovered: bool, cx: &mut Context<Self>) {
        if !hovered {
            if self.resting.as_ref().is_some_and(|(at, _)| *at == peek) {
                self.resting = None;
            }
            if self.next.as_ref() == Some(&peek) {
                self.next = None;
            }
            return;
        }
        self.next = None;
        if self.resting.as_ref().is_some_and(|(at, _)| *at == peek) {
            return;
        }
        let read = self.reading.as_ref().map(|reading| &reading.peek);
        if read == Some(&peek) {
            self.resting = None;
            return;
        }
        let dwelt = cx.spawn({
            let peek = peek.clone();
            async move |this, cx| {
                cx.background_executor().timer(DWELL).await;
                this.update(cx, |this, cx| {
                    this.resting = None;
                    this.read(peek, cx);
                })
                .ok();
            }
        });
        self.resting = Some((peek, dwelt));
    }

    /// Reads `peek`'s page unless it is already in the catalog, the provider turns its kind
    /// down, or the budget for the window is spent. While another read runs it waits as the next
    /// one, in place of any page that waited before it.
    fn read(&mut self, peek: Peek, cx: &mut Context<Self>) {
        let id = peek.id();
        let session = self.session.read(cx);
        if music::is_local_id(id)
            || Network::lost(cx)
            || !session.client().is_some_and(|client| client.reads_ahead())
        {
            return;
        }
        let Some(catalog) = session.catalog(id) else {
            return;
        };
        let skip = match &peek {
            Peek::Album(_) => catalog.peek_album(id).is_some(),
            Peek::Artist(_) => catalog.peek_artist(id).is_some(),
            Peek::Playlist(_, rows) => {
                *rows == 0 || *rows > ROWS || catalog.peek_playlist(id).is_some()
            }
        };
        if skip {
            return;
        }
        if self.reading.is_some() {
            self.next = Some(peek);
            return;
        }
        if !self.afford() {
            return;
        }

        let read = self.io.spawn({
            let peek = peek.clone();
            async move {
                let id = peek.id();
                let result = match &peek {
                    Peek::Album(_) => catalog.album(id).await.map(drop),
                    Peek::Artist(_) => catalog.artist(id).await.map(drop),
                    Peek::Playlist(..) => catalog.playlist(id).await.map(drop),
                };
                if let Err(error) = result {
                    log::debug!("ahead: cannot read {peek:?}: {error:#}");
                }
            }
        });
        let abort = read.abort_handle();
        let heard = cx.spawn(async move |this, cx| {
            let _ = read.await;
            this.update(cx, |this, cx| {
                this.reading = None;
                if let Some(next) = this.next.take() {
                    this.read(next, cx);
                }
            })
            .ok();
        });
        self.reading = Some(Reading {
            peek,
            read: abort,
            _heard: heard,
        });
    }

    /// Counts one more read against [`BUDGET`], or says no when the window has spent it.
    fn afford(&mut self) -> bool {
        let now = Instant::now();
        while self
            .spent
            .front()
            .is_some_and(|at| now.duration_since(*at) >= WINDOW)
        {
            self.spent.pop_front();
        }
        if self.spent.len() >= BUDGET {
            log::debug!("ahead: budget spent, reading nothing ahead for now");
            return false;
        }
        self.spent.push_back(now);
        true
    }

    /// Drops the wait, the read on its way and the page that waited, once there is no account
    /// left to read for.
    fn stop(&mut self) {
        self.resting = None;
        self.next = None;
        self.spent.clear();
        if let Some(reading) = self.reading.take() {
            reading.read.abort();
        }
    }
}
