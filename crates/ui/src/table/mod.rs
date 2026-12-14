mod layout;

use std::cell::Cell as StdCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use gpui::prelude::*;
use gpui::{
    AbsoluteLength, AnyElement, App, Context, Corners, Div, DragMoveEvent, Empty, Entity,
    EventEmitter, FocusHandle, Focusable, Global, Interactivity, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Point, ScrollHandle, SharedString, Stateful, StyleRefinement, TextAlign,
    Window, actions, div, point, px, svg,
};

use crate::artwork::{PREFETCH_REACH, Prefetch};
use crate::filters::FilterChange;
use crate::glass::{blurring, liquid, popover_surface};
use crate::glow::Glow;
use crate::menu::Menu;
use crate::metrics::{Text, Type, Typeset as _, snapped, text_width};
use crate::pin::{Pin, Pinnable};
use crate::popup::Popup;
use crate::skeleton::Skeleton;
use crate::theme::ActiveTheme as _;
use crate::tooltip::{Perch, Tipped as _};
use crate::{Filter, SortAxis};

pub use layout::{ColumnSpec, Layout, Sort, Sorting, Width, rank};
use layout::{PADDING, Resolved, SORT_ROOM, TRAIL, reordered, resolve, shifted, stretch};

actions!(
    table,
    [SelectNext, SelectPrevious, Deselect, Activate, Remove]
);

pub const TABLE_CONTEXT: &str = "Table";

const MIN_CELL: Pixels = px(24.);
const GRIP: Pixels = px(9.);
/// Rows kept ready past the visible ones: two below, and one above so a row emerging
/// from behind the head is already drawn rather than popping in as the head lifts.
const OVERSCAN: usize = 2;
const OVERSCAN_ABOVE: usize = 1;
/// How tall a skeleton bar stands against its row.
const SKELETON_BAR: f32 = 0.3;
/// The most skeleton rows past the last row looked up as they fade, more than a screen holds.
const LEAVERS_MAX: usize = 256;
/// How far a skeleton bar reaches across its cell, stepped by row and column so the column
/// edges do not line up into a grid.
const SKELETON_REACH: [f32; 5] = [0.6, 0.85, 0.45, 0.7, 0.55];

pub const ROW_GROUP: &str = "table-row";
/// Under Liquid Glass, Cider's: rows are neither ruled off nor lit while playing, the pointer
/// lights one this faintly with the foreground colour, and rows set their text this much
/// larger than the body size.
const HOVER: f32 = 0.04;
const ROW_TEXT: f32 = 1.07;
/// How much taller than the theme's row a Liquid Glass row stands, so the list breathes as
/// Cider's does.
const ROW_AIR: Pixels = px(14.);

/// The height of one row, snapped to the device's pixels.
fn row_height(window: &Window, cx: &App) -> Pixels {
    let air = match liquid(cx) {
        true => ROW_AIR,
        false => Pixels::ZERO,
    };
    snapped(cx.theme().metrics.row + air, window)
}

pub struct Cell<F> {
    pub field: F,
    pub width: Pixels,
    pub height: Pixels,
    pub align: TextAlign,
    pub display: usize,
    pub row: usize,
    /// The source evaluates this once per drawn row. Hidden thumbnails skip the lookup.
    pub playing: bool,
}

impl<F> Cell<F> {
    pub fn frame(&self) -> Div {
        self.box_of(div())
            .min_w_0()
            .truncate()
            .text_align(self.align)
            .line_height(self.height)
    }

    pub fn middle(&self) -> Div {
        self.box_of(div()).flex().items_center()
    }

    fn box_of(&self, base: Div) -> Div {
        base.w(self.width + PADDING * 2.)
            .flex_none()
            .h_full()
            .px(PADDING)
    }
}

/// The room a table holds while its source loads with nothing to show yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pending {
    /// The source knows how many rows are coming.
    Rows(usize),
    /// The count is unknown, so the skeletons fill the viewport.
    Screen,
}

pub trait TableSource: 'static {
    type Field: Copy + PartialEq + 'static;

    fn columns(&self) -> &'static [ColumnSpec<Self::Field>];
    fn rows(&self, cx: &App) -> usize;

    fn populated(&self, _field: Self::Field, _cx: &App) -> bool {
        true
    }
    fn cell(&self, cell: Cell<Self::Field>, cx: &mut App) -> AnyElement;

    fn picking(&self) -> bool {
        false
    }

    fn context_menu(&self, _rows: &[usize], _visible: &[Self::Field], _cx: &App) -> Option<Menu> {
        None
    }

    fn context_menu_will_open(&self, _rows: &[usize], _cx: &App) {}

    fn pin(&self, _row: usize, _cx: &App) -> Option<Pin> {
        None
    }

    /// Text shown over the whole row the moment the pointer reaches it, following the pointer
    /// for as long as it stays.
    fn tip(&self, _row: usize, _cx: &App) -> Option<SharedString> {
        None
    }

    fn group(&self, _field: Self::Field, _row: usize, _cx: &App) -> Option<SharedString> {
        None
    }

    fn compare(&self, _field: Self::Field, a: usize, b: usize, _cx: &App) -> Ordering {
        a.cmp(&b)
    }

    /// Puts `rows` in `direction` order by `field`, keeping rows that tie in the order given.
    /// The default compares pairs through `compare`. A source whose comparison reads entities
    /// overrides this to read what it needs once per sort.
    fn sort(&self, field: Self::Field, direction: Sort, rows: &mut [usize], cx: &App) {
        match direction {
            Sort::Ascending => rows.sort_by(|&a, &b| self.compare(field, a, b, cx)),
            Sort::Descending => rows.sort_by(|&a, &b| self.compare(field, b, a, cx)),
        }
    }

    fn matches(&self, _row: usize, _query: &str, _cx: &App) -> bool {
        true
    }

    /// The axes the filter menu draws. They describe the whole list rather than the rows in
    /// view, so a choice that narrows the table to nothing still leaves every axis standing.
    fn filter_axes(&self, _cx: &App) -> Vec<Filter> {
        vec![]
    }

    /// Returns `true` if the change was applied or `false` if it's not handled by this source
    fn filter(&mut self, _change: FilterChange, _cx: &App) -> bool {
        false
    }

    fn filtered(&self, _cx: &App) -> bool {
        false
    }

    fn playing(&self, _row: usize, _cx: &App) -> bool {
        false
    }

    fn is_loading(&self, _cx: &App) -> bool {
        false
    }

    /// The skeleton rows to draw while the source has no rows yet, so the page keeps the
    /// height it is about to have. A loading source fills the viewport by default, and `None`
    /// leaves the table empty while it waits.
    fn pending(&self, cx: &App) -> Option<Pending> {
        self.is_loading(cx).then_some(Pending::Screen)
    }
}

fn frame(width: Pixels, align: TextAlign) -> Div {
    div()
        .w(width)
        .flex_none()
        .min_w_0()
        .truncate()
        .text_align(align)
}

pub struct TableDelegate<S: TableSource> {
    source: S,
    columns: Vec<Resolved<S::Field>>,
    width: Pixels,
    layout: Layout,
    heads: Vec<Pixels>,
    measured: Option<(i18n::Language, Pixels, SharedString)>,
    selected: Option<usize>,
    anchor: Option<usize>,
    marked: HashSet<usize>,
    sort: Option<(S::Field, Sort)>,
    query: String,
    order: Vec<usize>,
    /// Display positions indexed by source row; filtered rows have no position.
    positions: Vec<Option<usize>>,
}

impl<S: TableSource> TableDelegate<S> {
    pub fn new(source: S, width: Pixels, cx: &App) -> Self {
        let heads = vec![Pixels::ZERO; source.columns().len()];
        let blank = vec![false; heads.len()];
        let columns = resolve(
            source.columns(),
            width,
            cx.theme().metrics,
            &Layout::default(),
            &heads,
            &blank,
        );
        let mut delegate = Self {
            source,
            columns,
            width,
            layout: Layout::default(),
            heads,
            measured: None,
            selected: None,
            anchor: None,
            marked: HashSet::new(),
            sort: None,
            query: String::new(),
            order: Vec::new(),
            positions: Vec::new(),
        };
        delegate.reorder(cx);
        delegate
    }

    /// Returns whether the language or font changed, even if the title widths match.
    fn measure(&mut self, window: &Window, cx: &App) -> bool {
        let stamp = (
            i18n::language(),
            window.rem_size(),
            window.text_style().font_family,
        );
        if self.measured.as_ref() == Some(&stamp) {
            return false;
        }
        self.measured = Some(stamp);

        let heads: Vec<Pixels> = self
            .source
            .columns()
            .iter()
            .map(|spec| text_width(spec.label(), window))
            .collect();
        if heads != self.heads {
            self.heads = heads;
            self.relayout(cx);
        }
        true
    }

    pub fn source(&self) -> &S {
        &self.source
    }

    pub fn source_mut(&mut self) -> &mut S {
        &mut self.source
    }

    pub fn with_sort(mut self, field: S::Field, direction: Sort, cx: &App) -> Self {
        self.sort = Some((field, direction));
        self.reorder(cx);
        self
    }

    pub fn set_width(&mut self, width: Pixels, cx: &App) {
        self.width = width;
        self.relayout(cx);
    }

    fn rebuild(&mut self, cx: &App) {
        self.relayout(cx);
        self.reorder(cx);
    }

    pub fn row(&self, display: usize) -> usize {
        self.order.get(display).copied().unwrap_or(display)
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Returns marked rows in display order, followed by any hidden marks. Returns the caret's
    /// row if there are no marks.
    pub fn picked(&self) -> Vec<usize> {
        if self.marked.is_empty() {
            return self.selected.into_iter().collect();
        }
        if self.marked.len() == 1 {
            return self.marked.iter().copied().collect();
        }
        let mut rows: Vec<usize> = self
            .order
            .iter()
            .copied()
            .filter(|row| self.marked.contains(row))
            .collect();
        if rows.len() < self.marked.len() {
            let shown: HashSet<usize> = rows.iter().copied().collect();
            let mut unshown: Vec<usize> = self
                .marked
                .iter()
                .copied()
                .filter(|row| !shown.contains(row))
                .collect();
            unshown.sort_unstable();
            rows.extend(unshown);
        }
        rows
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
        self.anchor = None;
        self.marked.clear();
    }

    fn pick(&mut self, row: usize, extend: bool, toggle: bool) {
        if !self.source.picking() {
            self.marked.clear();
            self.marked.insert(row);
            self.selected = Some(row);
            self.anchor = Some(row);
            return;
        }
        if toggle {
            if self.marked.contains(&row) {
                self.marked.remove(&row);
                if self.selected == Some(row) {
                    self.selected = self.marked.iter().copied().next();
                }
                if self.anchor == Some(row) {
                    self.anchor = self.selected;
                }
            } else {
                self.marked.insert(row);
                self.selected = Some(row);
                self.anchor = Some(row);
            }
            return;
        }
        if extend && self.anchor.is_some() {
            self.selected = Some(row);
            self.marked = self.span_rows();
            return;
        }
        self.marked.clear();
        self.marked.insert(row);
        self.selected = Some(row);
        self.anchor = Some(row);
    }

    fn holds(&self, row: usize) -> bool {
        self.marked.contains(&row) || self.selected == Some(row)
    }

    fn span_rows(&self) -> HashSet<usize> {
        match self.picked_span() {
            Some((lo, hi)) => self.order[lo..=hi].iter().copied().collect(),
            None => self.selected.into_iter().collect(),
        }
    }

    fn picked_span(&self) -> Option<(usize, usize)> {
        let caret = self.display_of(self.selected?)?;
        let origin = self
            .anchor
            .and_then(|row| self.display_of(row))
            .unwrap_or(caret);
        Some(match origin <= caret {
            true => (origin, caret),
            false => (caret, origin),
        })
    }

    fn display_of(&self, row: usize) -> Option<usize> {
        self.positions.get(row).copied().flatten()
    }

    pub fn group(&self, display: usize, cx: &App) -> Option<SharedString> {
        let (field, _) = self.sort?;
        self.source.group(field, self.row(display), cx)
    }

    pub fn row_count(&self) -> usize {
        self.order.len()
    }

    fn visible(&self) -> Vec<S::Field> {
        self.columns
            .iter()
            .map(|column| column.spec.field)
            .collect()
    }

    fn relayout(&mut self, cx: &App) {
        let blank: Vec<bool> = self
            .source
            .columns()
            .iter()
            .map(|spec| !self.source.populated(spec.field, cx))
            .collect();

        self.columns = resolve(
            self.source.columns(),
            self.width,
            cx.theme().metrics,
            &self.layout,
            &self.heads,
            &blank,
        );
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn set_layout(&mut self, layout: Layout, cx: &App) {
        self.layout = layout;
        self.relayout(cx);
    }

    pub fn sorting(&self) -> Option<Sorting> {
        let (field, order) = self.sort?;
        let column = self
            .source
            .columns()
            .iter()
            .find(|spec| spec.field == field)?;

        Some(Sorting {
            column: column.key.to_owned(),
            order,
        })
    }

    pub fn set_sorting(&mut self, sorting: Option<Sorting>, cx: &App) {
        self.sort = sorting.and_then(|sorting| {
            let column = self
                .source
                .columns()
                .iter()
                .filter(|spec| spec.sortable)
                .find(|spec| spec.key == sorting.column)?;
            Some((column.field, sorting.order))
        });
        self.reorder(cx);
    }

    /// The columns the listener can show or hide. A column the source has nothing for is left
    /// out, since showing it would draw nothing.
    pub fn toggles(&self, cx: &App) -> Vec<Toggle> {
        self.source
            .columns()
            .iter()
            .filter(|spec| self.source.populated(spec.field, cx))
            .map(|spec| Toggle {
                key: spec.key,
                label: spec.label(),
                visible: !self.layout.hides(spec.key),
            })
            .collect()
    }

    pub fn cycle(&mut self, column: &str, cx: &App) {
        let next = match self.sorting() {
            Some(current) if current.column == column => match current.order {
                Sort::Ascending => Some(Sort::Descending),
                Sort::Descending => None,
            },
            _ => Some(Sort::Ascending),
        };
        self.set_sorting(
            next.map(|order| Sorting {
                column: column.to_owned(),
                order,
            }),
            cx,
        );
    }

    /// The columns the rows can be sorted by. A column the source has nothing for is left out,
    /// as it is from the table.
    pub fn sortables(&self, cx: &App) -> Vec<SortAxis> {
        let active = self.sorting();
        self.source
            .columns()
            .iter()
            .filter(|spec| spec.sortable && self.source.populated(spec.field, cx))
            .map(|spec| SortAxis {
                key: spec.key,
                label: spec.label(),
                order: active
                    .as_ref()
                    .filter(|it| it.column == spec.key)
                    .map(|it| it.order),
            })
            .collect()
    }

    pub fn set_query(&mut self, query: &str, cx: &App) {
        self.query = query.trim().to_lowercase();
        self.reorder(cx);
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    fn reorder(&mut self, cx: &App) {
        let every = self.query.is_empty() && !self.source.filtered(cx);
        let mut order: Vec<usize> = (0..self.source.rows(cx))
            .filter(|row| every || self.source.matches(*row, &self.query, cx))
            .collect();

        if let Some((field, direction)) = self.sort {
            self.source.sort(field, direction, &mut order, cx);
        }

        self.positions.clear();
        self.positions.resize(self.source.rows(cx), None);
        for (display, &row) in order.iter().enumerate() {
            self.positions[row] = Some(display);
        }
        self.order = order;
        self.prune_selection();
    }

    /// Keeps marks on rows the table shows and moves the caret if its mark is dropped.
    fn prune_selection(&mut self) {
        self.marked
            .retain(|&row| self.positions.get(row).is_some_and(Option::is_some));
        if self.selected.is_some_and(|row| !self.marked.contains(&row)) {
            self.selected = self.marked.iter().copied().next();
        }
        if self.anchor.is_some_and(|row| !self.marked.contains(&row)) {
            self.anchor = self.selected;
        }
    }

    fn inner_width(&self, col_ix: usize) -> Pixels {
        let trailing = col_ix + 1 == self.columns.len();
        let gutter = if trailing { TRAIL } else { Pixels::ZERO };
        (self.columns[col_ix].width - PADDING * 2. - gutter).max(MIN_CELL)
    }

    fn offset(&self, col_ix: usize) -> Pixels {
        self.columns
            .iter()
            .take(col_ix)
            .map(|column| column.width)
            .fold(Pixels::ZERO, |total, width| total + width)
    }

    fn direction(&self, field: S::Field) -> Option<Sort> {
        self.sort
            .filter(|(sorted, _)| *sorted == field)
            .map(|(_, direction)| direction)
    }
}

pub enum TableEvent {
    DoubleClicked(usize),
    Activated(usize),
    Removed,
    LayoutChanged,
    SortChanged,
}

pub struct Toggle {
    pub key: &'static str,
    pub label: SharedString,
    pub visible: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Viewport {
    pub top: Pixels,
    pub height: Pixels,
}

impl Viewport {
    pub fn measured(top: Pixels, height: Pixels, window: &Window) -> Self {
        Self {
            top: top.max(Pixels::ZERO),
            height: match height > Pixels::ZERO {
                true => height,
                false => window.viewport_size().height,
            },
        }
    }

    fn rows(&self, row: Pixels) -> usize {
        (self.height / row).ceil().max(0.) as usize + OVERSCAN + OVERSCAN_ABOVE
    }

    /// The first row to draw: the one under the top edge of the viewport — the head's
    /// band counts as in view, since the head is see-through on a glass window — and
    /// `OVERSCAN_ABOVE` more before it.
    fn first(&self, head: Pixels, row: Pixels) -> usize {
        let under_edge = ((self.top - head) / row).floor().max(0.) as usize;
        under_edge.saturating_sub(OVERSCAN_ABOVE)
    }
}

#[derive(Clone)]
struct ColumnResize {
    column: usize,
    origin: StdCell<Pixels>,
}

#[derive(Clone)]
struct ColumnMove {
    column: usize,
    origin: StdCell<Pixels>,
}

struct Sizing {
    column: usize,
    widths: Vec<Pixels>,
}

/// Only the cells move as a cached unit. Selection, hover, row menus and reveal
/// transitions stay on the live wrapper so they never replay a stale hit target.
struct RowCells<S: TableSource> {
    table: gpui::WeakEntity<TableState<S>>,
    look: CellLook,
}

#[derive(Clone, Copy, PartialEq)]
struct CellLook {
    display: usize,
    row: usize,
    height: Pixels,
    playing: bool,
    generation: u64,
}

impl<S: TableSource> Render for RowCells<S> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(table) = self.table.upgrade() else {
            return Empty.into_any_element();
        };
        let look = self.look;
        table.update(cx, |table, cx| {
            let delegate = &table.delegate;
            div()
                .flex()
                .size_full()
                .items_center()
                .children(delegate.columns.iter().enumerate().map(|(ix, column)| {
                    let cell = Cell {
                        field: column.spec.field,
                        width: delegate.inner_width(ix),
                        height: look.height,
                        align: column.spec.align,
                        display: look.display,
                        row: look.row,
                        playing: look.playing,
                    };
                    delegate.source.cell(cell, cx)
                }))
                .into_any_element()
        })
    }
}

/// The header follows the table until pinned. Its listeners still belong to the table.
struct TableHead<S: TableSource> {
    table: gpui::WeakEntity<TableState<S>>,
    look: HeadLook,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct HeadLook {
    generation: u64,
    height: Pixels,
    corners: Corners<Pixels>,
    stuck: bool,
    frosted: bool,
    bare: bool,
}

impl<S: TableSource> Render for TableHead<S> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(table) = self.table.upgrade() else {
            return Empty.into_any_element();
        };
        let look = self.look;
        table.update(cx, |table, cx| {
            table
                .header(look.height, look.corners, look.stuck, cx)
                .into_any_element()
        })
    }
}

pub struct TableState<S: TableSource> {
    head: Entity<TableHead<S>>,
    /// Only rows in the virtualized range own a view, regardless of library size.
    cells: HashMap<usize, Entity<RowCells<S>>>,
    generation: u64,
    delegate: TableDelegate<S>,
    viewport: Viewport,
    corners: Corners<Pixels>,
    focus: FocusHandle,
    scroll: Option<ScrollHandle>,
    context_menu: Option<(Vec<usize>, Point<Pixels>)>,
    moving: Option<(usize, usize)>,
    sizing: Option<Sizing>,
    /// The name this table's rows are remembered by as they cross in from their skeletons.
    reveal_key: SharedString,
}

impl<S: TableSource> EventEmitter<TableEvent> for TableState<S> {}

impl<S: TableSource> Focusable for TableState<S> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<S: TableSource> TableState<S> {
    pub fn new(delegate: TableDelegate<S>, cx: &mut Context<Self>) -> Self {
        let table = cx.weak_entity();
        let head = cx.new(|_| TableHead {
            table,
            look: HeadLook::default(),
        });
        // Content and column changes notify the table. Scrolling only sets its viewport.
        cx.observe_self(|this, _| this.generation = this.generation.wrapping_add(1))
            .detach();
        Self {
            head,
            cells: HashMap::new(),
            generation: 0,
            delegate,
            viewport: Viewport::default(),
            corners: Corners::default(),
            focus: cx.focus_handle(),
            scroll: None,
            context_menu: None,
            moving: None,
            sizing: None,
            reveal_key: SharedString::from(format!("table-row-{}", cx.entity_id())),
        }
    }

    pub fn follow(mut self, scroll: ScrollHandle) -> Self {
        self.scroll = Some(scroll);
        self
    }

    /// Whether the viewport is within one screenful of the last displayed row.
    pub fn near_end(&self, window: &Window, cx: &App) -> bool {
        let row = row_height(window, cx);
        let head = snapped(cx.theme().metrics.header, window);
        let end = head + row * self.delegate.order.len() as f32;
        self.viewport.top + self.viewport.height * 2. >= end
    }

    pub fn set_viewport(&mut self, viewport: Viewport) {
        self.viewport = viewport;
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        self.step(1, window, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        self.step(-1, window, cx);
    }

    fn deselect(&mut self, _: &Deselect, _: &mut Window, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.delegate.selected.is_none() && self.delegate.marked.is_empty() {
            return;
        }
        self.delegate.clear_selection();
        cx.notify();
    }

    fn activate(&mut self, _: &Activate, _: &mut Window, cx: &mut Context<Self>) {
        self.fire_activate(cx);
    }

    fn remove(&mut self, _: &Remove, _: &mut Window, cx: &mut Context<Self>) {
        self.fire_remove(cx);
    }

    fn fire_activate(&mut self, cx: &mut Context<Self>) {
        if self.delegate.marked.len() > 1 {
            return;
        }
        let Some(row) = self.delegate.selected else {
            return;
        };
        let Some(display) = self.delegate.display_of(row) else {
            return;
        };
        cx.emit(TableEvent::Activated(display));
    }

    fn fire_remove(&mut self, cx: &mut Context<Self>) {
        if self.delegate.selected.is_none() && self.delegate.marked.is_empty() {
            return;
        }
        cx.emit(TableEvent::Removed);
    }

    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.delegate.row_count();
        if count == 0 {
            return;
        }

        let display = match self
            .delegate
            .selected
            .and_then(|row| self.delegate.display_of(row))
        {
            Some(current) => current.saturating_add_signed(delta).min(count - 1),
            None if delta < 0 => count - 1,
            None => 0,
        };

        self.delegate
            .pick(self.delegate.row(display), window.modifiers().shift, false);
        self.reveal(display, window, cx);
        cx.notify();
    }

    fn reveal(&self, display: usize, window: &Window, cx: &App) {
        let Some(scroll) = &self.scroll else {
            return;
        };

        let metrics = cx.theme().metrics;
        let row = row_height(window, cx);
        let head = snapped(metrics.header, window);
        let top = head + row * display as f32;
        let above = self.viewport.top + head;
        let below = self.viewport.top + self.viewport.height;

        let delta = if top < above {
            top - above
        } else if top + row > below {
            top + row - below
        } else {
            return;
        };

        let offset = scroll.offset();
        scroll.set_offset(point(offset.x, offset.y - delta));
    }

    fn height(&self, head: Pixels, row: Pixels, count: usize) -> Pixels {
        head + row * count as f32
    }

    /// How many skeleton rows stand in for a source still loading its first rows, and zero
    /// once it has rows or asks for none.
    fn placeholders(&self, row: Pixels, cx: &App) -> usize {
        if self.delegate.row_count() > 0 {
            return 0;
        }
        match self.delegate.source.pending(cx) {
            None => 0,
            Some(Pending::Rows(count)) => count,
            Some(Pending::Screen) => (self.viewport.height / row).ceil().max(0.) as usize,
        }
    }

    /// The skeleton rows in the virtualised window, one bar per column, laid out like the
    /// rows that will replace them. Each is remembered as waiting, so the row that replaces
    /// it crosses in over it.
    fn skeletons(
        &self,
        head: Pixels,
        row_height: Pixels,
        count: usize,
        cx: &App,
    ) -> Vec<AnyElement> {
        let first = self.viewport.first(head, row_height);
        let last = (first + self.viewport.rows(row_height)).min(count);

        (first..last)
            .map(|display| {
                crate::reveal::waiting(&self.reveal_id(display), cx);
                self.skeleton(head, row_height, display, cx)
                    .into_any_element()
            })
            .collect()
    }

    /// How much still shows of each skeleton row past the last row, while a list that came
    /// in shorter than its skeletons lets the rest fade.
    fn leavers(&self, window: &mut Window, cx: &App) -> Vec<f32> {
        let count = self.delegate.row_count();
        crate::reveal::leavers(
            (count..count + LEAVERS_MAX).map(|display| self.reveal_id(display)),
            window,
            cx,
        )
        .into_iter()
        .map(|(_, shows)| shows)
        .collect()
    }

    /// Where the hand-over from a skeleton row to the row at `display` is remembered, one
    /// place per table and row.
    fn reveal_id(&self, display: usize) -> gpui::ElementId {
        gpui::ElementId::NamedInteger(self.reveal_key.clone(), display as u64)
    }

    /// One skeleton row, at `display`.
    fn skeleton(
        &self,
        head: Pixels,
        row_height: Pixels,
        display: usize,
        cx: &App,
    ) -> Stateful<Div> {
        let theme = cx.theme();
        let bar = row_height * SKELETON_BAR;
        div()
            .id(("skeleton", display))
            .absolute()
            .top(head + row_height * display as f32)
            .left_0()
            .w_full()
            .h(row_height)
            .flex()
            .items_center()
            .border_b_1()
            .border_color(theme.table_row_border)
            .children(
                self.delegate
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(ix, column)| {
                        let inner = self.delegate.inner_width(ix);
                        let skeleton = match column.spec.width {
                            Width::Thumb => Skeleton::new().size(theme.metrics.thumb),
                            _ => Skeleton::new()
                                .w(inner * SKELETON_REACH[(display + ix) % SKELETON_REACH.len()])
                                .h(bar),
                        };
                        div()
                            .w(inner + PADDING * 2.)
                            .flex_none()
                            .h_full()
                            .px(PADDING)
                            .flex()
                            .items_center()
                            .map(|this| match column.spec.align {
                                TextAlign::Right => this.justify_end(),
                                TextAlign::Center => this.justify_center(),
                                _ => this,
                            })
                            .child(skeleton)
                    }),
            )
    }

    pub fn delegate(&self) -> &TableDelegate<S> {
        &self.delegate
    }

    pub fn delegate_mut(&mut self) -> &mut TableDelegate<S> {
        &mut self.delegate
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }

    pub fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.delegate.rebuild(cx);
        cx.notify();
    }

    fn toggle_sort(&mut self, col_ix: usize, cx: &mut Context<Self>) {
        let Some(column) = self.delegate.columns.get(col_ix) else {
            return;
        };
        if !column.spec.sortable {
            return;
        }

        let key = column.spec.key;
        self.delegate.cycle(key, cx);
        cx.emit(TableEvent::SortChanged);
        cx.notify();
    }

    fn resize(&mut self, resize: &ColumnResize, to: Pixels, cx: &mut Context<Self>) {
        let start = match &self.sizing {
            Some(sizing) if sizing.column == resize.column => sizing.widths.clone(),
            _ => {
                let widths: Vec<Pixels> = self.delegate.columns.iter().map(|it| it.width).collect();
                self.sizing = Some(Sizing {
                    column: resize.column,
                    widths: widths.clone(),
                });
                widths
            }
        };
        if start.len() != self.delegate.columns.len() {
            return;
        }

        let anchor: Vec<Resolved<S::Field>> = self
            .delegate
            .columns
            .iter()
            .zip(&start)
            .map(|(column, width)| Resolved {
                spec: column.spec,
                width: *width,
                floor: column.floor,
            })
            .collect();
        let Some(widths) = stretch(&anchor, resize.column, to - resize.origin.get()) else {
            return;
        };

        let mut layout = self.delegate.layout.clone();
        layout.widths.extend(widths);
        self.delegate.set_layout(layout, cx);
        cx.emit(TableEvent::LayoutChanged);
        cx.notify();
    }

    fn move_column(&mut self, moved: &ColumnMove, to: Pixels, cx: &mut Context<Self>) {
        let target = shifted(
            &self.delegate.columns,
            moved.column,
            to - moved.origin.get(),
        );
        if self.moving == Some((moved.column, target)) {
            return;
        }
        self.moving = Some((moved.column, target));
        cx.notify();
    }

    fn finish_column_drag(&mut self, cx: &mut Context<Self>) {
        self.sizing = None;
        let Some((from, to)) = self.moving.take() else {
            return;
        };
        if from == to {
            cx.notify();
            return;
        }

        let mut layout = self.delegate.layout.clone();
        layout.order = reordered(&self.delegate.columns, from, to);
        self.delegate.set_layout(layout, cx);
        cx.emit(TableEvent::LayoutChanged);
        cx.notify();
    }

    /// The column heads. Under Liquid Glass they stand bare over the rows until the table is
    /// scrolled and the head pins (`stuck`), and only the sorted column shows its arrow.
    fn header(
        &self,
        head: Pixels,
        top: Corners<Pixels>,
        stuck: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = *cx.theme();
        let bare = liquid(cx);
        let surfaced = !bare || stuck;
        let last = self.delegate.columns.len().saturating_sub(1);
        let heads: Vec<_> = self
            .delegate
            .columns
            .iter()
            .enumerate()
            .map(|(ix, column)| {
                let sortable = column.spec.sortable;
                let room = match sortable {
                    true => SORT_ROOM,
                    false => Pixels::ZERO,
                };
                (
                    ix,
                    column.width,
                    self.delegate.inner_width(ix) - room,
                    column.spec.align,
                    column.spec.label(),
                    sortable,
                    self.delegate.direction(column.spec.field),
                    !column.spec.anchored,
                )
            })
            .collect();
        let marker = self.moving.and_then(|(from, to)| {
            let column = self.delegate.columns.get(to)?;
            (from != to).then(|| match to > from {
                true => self.delegate.offset(to) + column.width,
                false => self.delegate.offset(to),
            })
        });
        let handles: Vec<(usize, Pixels)> = self
            .delegate
            .columns
            .iter()
            .enumerate()
            .take(last)
            .filter(|(_, column)| !column.spec.anchored)
            .map(|(ix, _)| (ix, self.delegate.offset(ix + 1)))
            .collect();

        div()
            .relative()
            .flex()
            .flex_none()
            .h(head)
            .when(surfaced, |this| {
                this.when_else(
                    blurring(cx),
                    |this| popover_surface(this, cx),
                    |this| this.bg(theme.table_head),
                )
            })
            .rounded_tl(top.top_left)
            .rounded_tr(top.top_right)
            .border_b_1()
            .border_color(match surfaced && !bare {
                true => theme.table_row_border,
                false => gpui::transparent_black(),
            })
            .text_color(theme.table_head_foreground)
            .typeset_inline(Type::LabelMedium, cx)
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.finish_column_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.finish_column_drag(cx)),
            )
            .children(heads.into_iter().map(
                |(ix, width, inner, align, header, sortable, direction, movable)| {
                    let dragged = self.moving.is_some_and(|(from, _)| from == ix);
                    div()
                        .id(("head", ix))
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1()
                        .w(width)
                        .h_full()
                        .px(PADDING)
                        .overflow_hidden()
                        .when(dragged, |this| this.bg(theme.table_active))
                        .when(sortable, |this| {
                            this.cursor_pointer()
                                .hover(move |style| style.text_color(theme.foreground))
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseUpEvent, _, cx| {
                                        if this.moving.is_some() || this.sizing.is_some() {
                                            return;
                                        }
                                        this.toggle_sort(ix, cx);
                                    }),
                                )
                        })
                        .when(movable, |this| {
                            this.on_drag_move(cx.listener(
                                move |this, event: &DragMoveEvent<ColumnMove>, _, cx| {
                                    let moved = event.drag(cx).clone();
                                    if moved.column != ix {
                                        return;
                                    }
                                    this.move_column(&moved, event.event.position.x, cx);
                                },
                            ))
                            .on_drag(
                                ColumnMove {
                                    column: ix,
                                    origin: StdCell::new(Pixels::ZERO),
                                },
                                |moved, _, window, cx| {
                                    moved.origin.set(window.mouse_position().x);
                                    cx.new(|_| Empty)
                                },
                            )
                        })
                        .child(frame(inner, align).child(header))
                        .when(sortable && (!bare || direction.is_some()), |this| {
                            this.child(
                                svg()
                                    .path(icons::path(sort_icon(direction)))
                                    .size(px(12.))
                                    .flex_none()
                                    .text_color(match direction {
                                        Some(_) => theme.foreground,
                                        None => theme.table_head_foreground,
                                    }),
                            )
                        })
                },
            ))
            .children(
                handles
                    .into_iter()
                    .map(|(ix, edge)| resize_handle(ix, edge, cx)),
            )
            .when_some(marker, |this, marker| {
                this.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(marker - px(1.))
                        .w(px(2.))
                        .bg(theme.foreground),
                )
            })
    }

    fn rows(
        &mut self,
        head: Pixels,
        row_height: Pixels,
        leavers: &[f32],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = *cx.theme();
        let count = self.delegate.order.len();
        let first = self.viewport.first(head, row_height);
        let last = (first + self.viewport.rows(row_height)).min(count);
        let bottom = self.corners.bottom_left.max(self.corners.bottom_right);
        let mut previous = std::mem::take(&mut self.cells);
        let mut visible = HashMap::with_capacity(last.saturating_sub(first));
        let table = cx.weak_entity();
        let marked = &self.delegate.marked;
        let bare = liquid(cx);
        let hover = match bare {
            true => theme.foreground.opacity(HOVER),
            false => theme.table_hover,
        };

        // Rows that replace skeletons cross in over them, the ones higher up a little first.
        let mut lingering = Vec::new();
        let mut rows: Vec<AnyElement> = (first..last)
            .map(|display| {
                let crossing =
                    crate::reveal::crossing(&self.reveal_id(display), display - first, window, cx);
                if let Some(progress) = crossing {
                    lingering.push(
                        self.skeleton(head, row_height, display, cx)
                            .opacity(crate::reveal::lingering(progress))
                            .into_any_element(),
                    );
                }
                let row = self.delegate.row(display);
                let tail = display + 1 == count;
                let selected = marked.contains(&row);
                let playing = self.delegate.source.playing(row, cx);
                // The hover fill fades in and out where motion is on.
                let glow = match selected {
                    true => None,
                    false => Glow::new(("row", display).into(), window, cx),
                };
                let lit = glow
                    .as_ref()
                    .and_then(|glow| glow.fill((playing && !bare).then_some(theme.muted), hover));
                let look = CellLook {
                    display,
                    row,
                    height: row_height,
                    playing,
                    generation: self.generation,
                };
                let view = previous.remove(&row).unwrap_or_else(|| {
                    cx.new(|_| RowCells {
                        table: table.clone(),
                        look,
                    })
                });
                let changed = view.read(cx).look != look;
                if changed {
                    view.update(cx, |view, _| view.look = look);
                }
                let cells = view
                    .clone()
                    .cached(StyleRefinement::default().size_full())
                    .movable()
                    .stale(changed);
                visible.insert(row, view);

                div()
                    .id(("row", display))
                    .group(ROW_GROUP)
                    .absolute()
                    .top(head + row_height * display as f32)
                    .left_0()
                    .w_full()
                    .flex()
                    .items_center()
                    .h(row_height)
                    .when(tail, |this| {
                        this.rounded_bl(self.corners.bottom_left)
                            .rounded_br(self.corners.bottom_right)
                    })
                    .when(!bare && (!tail || bottom == Pixels::ZERO), |this| {
                        this.border_b_1().border_color(theme.table_row_border)
                    })
                    .when(bare, |this| {
                        this.text_size(theme.text(Text::Body) * ROW_TEXT)
                    })
                    .when(playing && !bare, |this| this.bg(theme.muted))
                    .when(selected, |this| this.bg(theme.table_active))
                    .when_some(lit, |this, lit| this.bg(lit))
                    .map(|this| match glow {
                        Some(glow) => glow.attach(this),
                        None if !selected => this.hover(move |style| style.bg(hover)),
                        None => this,
                    })
                    .when_some(self.delegate.source.pin(row, cx), Pinnable::pin)
                    .when_some(self.delegate.source.tip(row, cx), |this, text| {
                        this.tip_label(text, Perch::Follow)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus.clone(), cx);
                            this.delegate.pick(
                                row,
                                event.modifiers.shift,
                                event.modifiers.secondary(cx) && !event.modifiers.shift,
                            );
                            if event.click_count >= 2 {
                                cx.emit(TableEvent::DoubleClicked(display));
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            if !this.delegate.holds(row) {
                                this.delegate.pick(row, false, false);
                            }
                            let rows = this.delegate.picked();
                            let visible = this.delegate.visible();
                            if this
                                .delegate
                                .source
                                .context_menu(&rows, &visible, cx)
                                .is_some()
                            {
                                this.delegate.source.context_menu_will_open(&rows, cx);
                                window.focus(&this.focus.clone(), cx);
                                window.prevent_default();
                                cx.stop_propagation();
                                this.context_menu = Some((rows, event.position));
                                cx.notify();
                            }
                        }),
                    )
                    .child(cells)
                    .when_some(crossing, crate::reveal::arriving)
                    .into_any_element()
            })
            .collect();
        self.cells = visible;
        rows.extend(lingering);
        rows.extend(leavers.iter().enumerate().map(|(index, shows)| {
            self.skeleton(head, row_height, count + index, cx)
                .opacity(*shows)
                .into_any_element()
        }));
        rows.push(
            self.upcoming(first..last, row_height, cx)
                .into_any_element(),
        );
        rows
    }

    /// The thumbnail cells of the rows within `PREFETCH_REACH` of the drawn ones, laid out
    /// unseen so their covers are loading before they scroll in.
    fn upcoming(&self, drawn: Range<usize>, row_height: Pixels, cx: &mut App) -> Prefetch {
        let count = self.delegate.order.len();
        let reach = (self.viewport.height * PREFETCH_REACH / row_height)
            .ceil()
            .max(0.) as usize;
        let before = drawn.start.saturating_sub(reach)..drawn.start;
        let after = drawn.end..(drawn.end + reach).min(count);

        let mut cells = Vec::new();
        for display in before.chain(after) {
            let row = self.delegate.row(display);
            for (ix, column) in self.delegate.columns.iter().enumerate() {
                if !matches!(column.spec.width, Width::Thumb) {
                    continue;
                }
                let cell = Cell {
                    field: column.spec.field,
                    width: self.delegate.inner_width(ix),
                    height: row_height,
                    align: column.spec.align,
                    display,
                    row,
                    playing: false,
                };
                cells.push(self.delegate.source.cell(cell, cx));
            }
        }
        Prefetch::new(cells)
    }
}

fn resize_handle<S: TableSource>(
    ix: usize,
    edge: Pixels,
    cx: &mut Context<TableState<S>>,
) -> Stateful<Div> {
    div()
        .id(("grip", ix))
        .block_mouse_except_scroll()
        .absolute()
        .top_0()
        .bottom_0()
        .left(edge - GRIP / 2.)
        .w(GRIP)
        .cursor_col_resize()
        .on_drag_move(cx.listener(
            move |this, event: &DragMoveEvent<ColumnResize>, _, cx: &mut Context<TableState<S>>| {
                let resize = event.drag(cx).clone();
                if resize.column != ix {
                    return;
                }
                this.resize(&resize, event.event.position.x, cx);
            },
        ))
        .on_drag(
            ColumnResize {
                column: ix,
                origin: StdCell::new(Pixels::ZERO),
            },
            |resize, _, window, cx| {
                resize.origin.set(window.mouse_position().x);
                cx.new(|_| Empty)
            },
        )
}

fn unpinned(corners: Corners<Pixels>, pinned: Pixels) -> Corners<Pixels> {
    Corners {
        top_left: (corners.top_left - pinned).max(Pixels::ZERO),
        top_right: (corners.top_right - pinned).max(Pixels::ZERO),
        ..Corners::default()
    }
}

fn radii(style: &StyleRefinement, rem: Pixels) -> Corners<Pixels> {
    let resolve = |length: Option<AbsoluteLength>| {
        length
            .map(|length| length.to_pixels(rem))
            .unwrap_or_default()
            .max(Pixels::ZERO)
    };

    Corners {
        top_left: resolve(style.corner_radii.top_left),
        top_right: resolve(style.corner_radii.top_right),
        bottom_right: resolve(style.corner_radii.bottom_right),
        bottom_left: resolve(style.corner_radii.bottom_left),
    }
}

fn sort_icon(direction: Option<Sort>) -> &'static str {
    match direction {
        Some(Sort::Ascending) => "icons/chevron-up.svg",
        Some(Sort::Descending) => "icons/chevron-down.svg",
        None => "icons/chevrons-up-down.svg",
    }
}

impl<S: TableSource> Render for TableState<S> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.delegate.measure(window, cx) {
            self.generation = self.generation.wrapping_add(1);
        }

        let metrics = cx.theme().metrics;
        let row = row_height(window, cx);
        let head = snapped(metrics.header, window);
        let placeholders = self.placeholders(row, cx);
        // Skeleton rows past the last row that came fade out where they stood, the table
        // keeping its height for them until they have gone.
        let leavers = match placeholders {
            0 => self.leavers(window, cx),
            _ => Vec::new(),
        };
        let height = self.height(
            head,
            row,
            (self.delegate.row_count() + leavers.len()).max(placeholders),
        );
        let pinned = snapped(self.viewport.top.clamp(Pixels::ZERO, height - head), window);
        let top = unpinned(self.corners, pinned);
        // With Blur UI on the rows pass behind the head and it frosts them in the material of a
        // context menu. Without it nothing passes behind the head, so it needs nothing behind it
        // either: on a see-through window it is the page plus its own tint, the same glass as
        // the rest. An opaque window keeps the page painted under it, which is what the
        // head's own alpha has always been mixed against.
        let frosted = blurring(cx);
        let look = HeadLook {
            generation: self.generation,
            height: head,
            corners: top,
            stuck: pinned > Pixels::ZERO,
            frosted,
            bare: liquid(cx),
        };
        let changed = self.head.read(cx).look != look;
        if changed {
            self.head.update(cx, |view, _| view.look = look);
        }
        let header = self
            .head
            .clone()
            .cached(StyleRefinement::default().w_full().h(head))
            .movable()
            .stale(changed);
        let backdrop = (!frosted && !cx.theme().transparent).then(|| cx.theme().background);
        let masked = match frosted {
            true => pinned,
            false => pinned + head,
        };
        let context_menu = self.context_menu.clone().and_then(|(rows, position)| {
            let visible = self.delegate.visible();
            self.delegate
                .source
                .context_menu(&rows, &visible, cx)
                .map(|menu| {
                    Popup::new(position, menu).on_close(cx.listener(|this, _, _, cx| {
                        this.context_menu = None;
                        cx.notify();
                    }))
                })
        });

        div()
            .key_context(TABLE_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::deselect))
            .on_action(cx.listener(Self::activate))
            .on_action(cx.listener(Self::remove))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                if this.context_menu.is_some() {
                    return;
                }
                if this.delegate.selected.is_none() && this.delegate.marked.is_empty() {
                    return;
                }
                this.delegate.clear_selection();
                cx.notify();
            }))
            .relative()
            .w_full()
            .h(height)
            // Rows sit below the head rather than behind it: the band the head occupies
            // is masked out of them, so a see-through head hides what it covers as
            // completely as an opaque one ever did — no ghost of artwork, no glyph the
            // text system culled while the quad beside it survived — and a row under
            // there cannot be clicked either, because a content mask clips hitboxes
            // too. The inner block is offset back up by the same amount, so every row
            // keeps the position the virtualiser gave it.
            .child(
                div()
                    .absolute()
                    .top(masked)
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .top(-masked)
                            .left_0()
                            .right_0()
                            .h(height)
                            .children(match placeholders {
                                0 => self.rows(head, row, &leavers, window, cx),
                                count => self.skeletons(head, row, count, cx),
                            }),
                    ),
            )
            .child(
                div()
                    .block_mouse_except_scroll()
                    .absolute()
                    .top(pinned)
                    .left_0()
                    .w_full()
                    .when_some(backdrop, |this, backdrop| this.bg(backdrop))
                    .rounded_tl(top.top_left)
                    .rounded_tr(top.top_right)
                    .child(header),
            )
            .when_some(context_menu, |this, menu| this.child(menu))
    }
}

#[derive(IntoElement)]
pub struct Table<S: TableSource> {
    base: Div,
    state: Entity<TableState<S>>,
}

impl<S: TableSource> Styled for Table<S> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl<S: TableSource> InteractiveElement for Table<S> {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl<S: TableSource> RenderOnce for Table<S> {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let corners = radii(self.base.style(), window.rem_size());
        self.state.update(cx, |state, _| state.corners = corners);

        self.base.child(self.state)
    }
}

pub fn table<S: TableSource>(state: &Entity<TableState<S>>) -> Table<S> {
    Table {
        base: div(),
        state: state.clone(),
    }
}

#[derive(Default)]
struct Shown(Option<Box<dyn Listing>>);

impl Global for Shown {}

pub fn show_listing(table: Box<dyn Listing>, cx: &mut App) {
    cx.default_global::<Shown>().0 = Some(table);
}

pub fn clear_listing(cx: &mut App) {
    if cx.has_global::<Shown>() {
        cx.global_mut::<Shown>().0 = None;
    }
}

pub fn shown_listing(cx: &App) -> Option<Box<dyn Listing>> {
    Some(cx.try_global::<Shown>()?.0.as_ref()?.boxed())
}

pub trait Listing {
    fn layout(&self, cx: &App) -> Layout;
    fn set_layout(&self, layout: Layout, cx: &mut App);
    fn sorting(&self, cx: &App) -> Option<Sorting>;
    fn set_sorting(&self, sorting: Option<Sorting>, cx: &mut App);
    fn sortables(&self, cx: &App) -> Vec<SortAxis>;
    fn cycle_sort(&self, column: &str, cx: &mut App);
    fn row_count(&self, cx: &App) -> usize;
    fn filters(&self, cx: &App) -> Vec<Filter>;
    fn filter(&self, change: FilterChange, cx: &mut App);
    fn filtering(&self, cx: &App) -> bool;
    fn narrowed(&self, cx: &App) -> bool;
    fn toggles(&self, cx: &App) -> Vec<Toggle>;
    fn set_width(&self, width: Pixels, cx: &mut App);
    fn set_query(&self, query: &str, cx: &mut App);
    fn set_viewport(&self, viewport: Viewport, cx: &mut App);
    fn rebuild(&self, cx: &mut App);
    fn refresh(&self, cx: &mut App);
    fn element(&self) -> AnyElement;
    fn boxed(&self) -> Box<dyn Listing>;
    fn claim(&self, cx: &mut App) {
        show_listing(self.boxed(), cx);
    }
    fn select_next(&self, window: &mut Window, cx: &mut App);
    fn select_previous(&self, window: &mut Window, cx: &mut App);
    fn deselect(&self, cx: &mut App);
    fn activate(&self, cx: &mut App);
    fn remove(&self, cx: &mut App);
}

impl<S: TableSource> Listing for Entity<TableState<S>> {
    fn layout(&self, cx: &App) -> Layout {
        self.read(cx).delegate().layout().clone()
    }

    fn set_layout(&self, layout: Layout, cx: &mut App) {
        self.update(cx, |table, cx| {
            table.delegate_mut().set_layout(layout, cx);
            table.refresh(cx);
        });
    }

    fn sorting(&self, cx: &App) -> Option<Sorting> {
        self.read(cx).delegate().sorting()
    }

    fn set_sorting(&self, sorting: Option<Sorting>, cx: &mut App) {
        self.update(cx, |table, cx| {
            table.delegate_mut().set_sorting(sorting, cx);
            table.refresh(cx);
        });
    }

    fn sortables(&self, cx: &App) -> Vec<SortAxis> {
        self.read(cx).delegate().sortables(cx)
    }

    fn cycle_sort(&self, column: &str, cx: &mut App) {
        let column = column.to_owned();
        self.update(cx, |table, cx| {
            table.delegate_mut().cycle(&column, cx);
            table.refresh(cx);
            cx.emit(TableEvent::SortChanged);
        });
    }

    fn toggles(&self, cx: &App) -> Vec<Toggle> {
        self.read(cx).delegate().toggles(cx)
    }

    fn row_count(&self, cx: &App) -> usize {
        self.read(cx).delegate().row_count()
    }

    fn filters(&self, cx: &App) -> Vec<Filter> {
        self.read(cx).delegate().source().filter_axes(cx)
    }

    fn filter(&self, change: FilterChange, cx: &mut App) {
        self.update(cx, |table, cx| {
            if table.delegate_mut().source_mut().filter(change, cx) {
                table.delegate_mut().reorder(cx);
                table.refresh(cx);
            }
        });
    }

    fn filtering(&self, cx: &App) -> bool {
        let delegate = self.read(cx).delegate();
        !delegate.query().is_empty() || delegate.source().filtered(cx)
    }

    fn narrowed(&self, cx: &App) -> bool {
        self.read(cx).delegate().source().filtered(cx)
    }

    fn set_width(&self, width: Pixels, cx: &mut App) {
        self.update(cx, |table, cx| {
            table.delegate_mut().set_width(width, cx);
            table.refresh(cx);
        });
    }

    fn set_query(&self, query: &str, cx: &mut App) {
        self.update(cx, |table, cx| {
            table.delegate_mut().set_query(query, cx);
            table.refresh(cx);
        });
    }

    fn set_viewport(&self, viewport: Viewport, cx: &mut App) {
        self.update(cx, |table, _| table.set_viewport(viewport));
    }

    fn rebuild(&self, cx: &mut App) {
        self.update(cx, |table, cx| table.rebuild(cx));
    }

    fn refresh(&self, cx: &mut App) {
        self.update(cx, |table, cx| table.refresh(cx));
    }

    fn element(&self) -> AnyElement {
        table(self).into_any_element()
    }

    fn boxed(&self) -> Box<dyn Listing> {
        Box::new(self.clone())
    }

    fn select_next(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |table, cx| {
            window.focus(&table.focus.clone(), cx);
            table.step(1, window, cx);
        });
    }

    fn select_previous(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |table, cx| {
            window.focus(&table.focus.clone(), cx);
            table.step(-1, window, cx);
        });
    }

    fn deselect(&self, cx: &mut App) {
        self.update(cx, |table, cx| {
            table.delegate.clear_selection();
            table.context_menu = None;
            cx.notify();
        });
    }

    fn activate(&self, cx: &mut App) {
        self.update(cx, |table, cx| table.fire_activate(cx));
    }

    fn remove(&self, cx: &mut App) {
        self.update(cx, |table, cx| table.fire_remove(cx));
    }
}
