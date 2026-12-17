//! The text view with its decorations, and the line number gutter beside it.

use crate::editor::{TAB_WIDTH, line_text};
use crate::theme::Palette;
use relm4::gtk::{self, glib, graphene, pango, prelude::*, subclass::prelude::*};
use std::cell::Cell;

const RULER_COLUMN: usize = 80;
/// Space on either side of the line numbers.
const GUTTER_PAD: i32 = 20;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct EditorView {
        pub palette: Cell<Option<Palette>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EditorView {
        const NAME: &'static str = "RiteEditorView";
        type Type = super::EditorView;
        type ParentType = gtk::TextView;
    }

    impl ObjectImpl for EditorView {}
    impl WidgetImpl for EditorView {}

    impl TextViewImpl for EditorView {
        fn snapshot_layer(&self, layer: gtk::TextViewLayer, snapshot: gtk::Snapshot) {
            self.parent_snapshot_layer(layer, snapshot.clone());
            match layer {
                gtk::TextViewLayer::BelowText => self.obj().draw_guides(&snapshot),
                gtk::TextViewLayer::AboveText => self.obj().draw_caret(&snapshot),
                _ => {}
            }
        }
    }

    #[derive(Default)]
    pub struct LineNumbers {
        pub view: glib::WeakRef<super::EditorView>,
        /// Digits in the last line number, which set the width.
        pub digits: Cell<usize>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LineNumbers {
        const NAME: &'static str = "RiteLineNumbers";
        type Type = super::LineNumbers;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for LineNumbers {}

    impl WidgetImpl for LineNumbers {
        fn measure(&self, orientation: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let Some(view) = self.view.upgrade() else { return (0, 0, -1, -1) };
            if orientation == gtk::Orientation::Vertical {
                return (0, 0, -1, -1);
            }
            let width = (self.digits.get().max(2) as f32 * view.char_width()).ceil() as i32 + GUTTER_PAD * 2;
            (width, width, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(view) = self.view.upgrade() {
                self.obj().draw(&view, snapshot);
            }
        }
    }
}

glib::wrapper! {
    pub struct EditorView(ObjectSubclass<imp::EditorView>)
        @extends gtk::TextView, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Scrollable;
}

glib::wrapper! {
    pub struct LineNumbers(ObjectSubclass<imp::LineNumbers>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl EditorView {
    pub fn new(buffer: &gtk::TextBuffer, palette: Palette) -> Self {
        let view: Self = glib::Object::builder().property("buffer", buffer).build();
        view.imp().palette.set(Some(palette));
        view
    }

    fn palette(&self) -> Palette {
        self.imp().palette.get().unwrap_or_else(Palette::monokai)
    }

    /// Advance of one character of the (monospace) font.
    pub fn char_width(&self) -> f32 {
        let layout = self.create_pango_layout(Some("MMMMMMMMMM"));
        layout.size().0 as f32 / pango::SCALE as f32 / 10.0
    }

    /// Height of one visual row.
    pub fn row_height(&self) -> i32 {
        self.iter_location(&self.buffer().start_iter()).height()
    }

    /// The long-line ruler and dim indentation guides.
    fn draw_guides(&self, snapshot: &gtk::Snapshot) {
        let buffer = self.buffer();
        let visible = self.visible_rect();
        let p = self.palette();
        let char_w = self.char_width();
        // Where every line's text begins, in buffer coordinates.
        let origin = self.iter_location(&buffer.start_iter()).x() as f32;
        let col_x = |col: usize| (origin + col as f32 * char_w).floor();

        snapshot.append_color(
            &p.foreground.rgba(0.22),
            &graphene::Rect::new(col_x(RULER_COLUMN), visible.y() as f32, 1.0, visible.height() as f32),
        );

        // The visible lines, widened to the nearest non-blank line on either
        // side, which is all the indent guides of blank lines depend on.
        let first = self.line_at_y(visible.y()).0.line();
        let last = self.line_at_y(visible.y() + visible.height()).0.line();
        let count = buffer.line_count();
        let blank = |l: i32| line_text(&buffer, l).is_none_or(|t| indent_columns(&t).is_none());
        let lo = (0..first).rev().find(|&l| !blank(l)).unwrap_or(0);
        let hi = (last + 1..count).find(|&l| !blank(l)).unwrap_or(count - 1).max(last);
        let texts: Vec<String> = (lo..=hi).map(|l| line_text(&buffer, l).unwrap_or_default()).collect();
        let indents = fill_indents(&texts);

        let color = p.foreground.rgba(0.14);
        for line in first..=last {
            let levels = indents[(line - lo) as usize] / TAB_WIDTH;
            let Some(start) = buffer.iter_at_line(line) else { break };
            let (y, h) = self.line_yrange(&start);
            for level in 0..levels {
                let rect = graphene::Rect::new(col_x(level * TAB_WIDTH), y as f32, 1.0, h as f32);
                snapshot.append_color(&color, &rect);
            }
        }
    }

    /// The cursor while text is selected; the view itself only draws an unselected cursor.
    fn draw_caret(&self, snapshot: &gtk::Snapshot) {
        if !self.buffer().has_selection() || !self.has_focus() {
            return;
        }
        let (strong, _) = self.cursor_locations(None);
        let rect = graphene::Rect::new(strong.x() as f32, strong.y() as f32, 1.0, strong.height() as f32);
        snapshot.append_color(&self.palette().foreground.rgba(1.0), &rect);
    }
}

impl LineNumbers {
    /// A gutter for `view`, which redraws it as the view scrolls and changes.
    pub fn attach(view: &EditorView, scroller: &gtk::ScrolledWindow) {
        let gutter: Self = glib::Object::new();
        gutter.imp().view.set(Some(view));
        gutter.imp().digits.set(view.buffer().line_count().to_string().len());
        view.set_gutter(gtk::TextWindowType::Left, Some(&gutter));

        let adjustment = scroller.vadjustment();
        adjustment.connect_value_changed(glib::clone!(#[weak] gutter, move |_| gutter.queue_draw()));
        // Upper and page size change with the window size and so with the wrapping.
        adjustment.connect_changed(glib::clone!(#[weak] gutter, move |_| gutter.queue_draw()));
        view.buffer().connect_changed(glib::clone!(#[weak] gutter, move |buffer| {
            let digits = buffer.line_count().to_string().len();
            if gutter.imp().digits.replace(digits) != digits {
                gutter.queue_resize();
            }
            gutter.queue_draw();
        }));
    }

    fn draw(&self, view: &EditorView, snapshot: &gtk::Snapshot) {
        let visible = view.visible_rect();
        let color = view.palette().gutter.rgba(1.0);
        let layout = view.create_pango_layout(None);
        let width = self.width();
        let (mut line, _) = view.line_at_y(visible.y());
        loop {
            let (y, _) = view.line_yrange(&line);
            if y > visible.y() + visible.height() {
                break;
            }
            // Centred on the line's first visual row, like the text in it.
            let row = view.iter_location(&line);
            layout.set_text(&(line.line() + 1).to_string());
            let (w, h) = layout.pixel_size();
            let (_, top) = view.buffer_to_window_coords(gtk::TextWindowType::Left, 0, y);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(
                (width - GUTTER_PAD - w) as f32,
                top as f32 + (row.height() - h) as f32 / 2.0,
            ));
            snapshot.append_layout(&layout, &color);
            snapshot.restore();
            if !line.forward_line() {
                break;
            }
        }
    }
}

fn indent_columns(line: &str) -> Option<usize> {
    let n = line.chars().take_while(|c| *c == ' ').count();
    (n < line.chars().count()).then_some(n)
}

/// Indentation per line. Blank lines take the smaller of the neighbouring
/// indents so the guides run unbroken through them.
fn fill_indents(texts: &[String]) -> Vec<usize> {
    let raw: Vec<Option<usize>> = texts.iter().map(|t| indent_columns(t)).collect();
    let mut prev = vec![0; raw.len()];
    let mut next = vec![0; raw.len()];
    let mut last = 0;
    for (i, r) in raw.iter().enumerate() {
        if let Some(n) = r {
            last = *n;
        }
        prev[i] = last;
    }
    last = 0;
    for (i, r) in raw.iter().enumerate().rev() {
        if let Some(n) = r {
            last = *n;
        }
        next[i] = last;
    }
    raw.iter()
        .enumerate()
        .map(|(i, r)| r.unwrap_or_else(|| prev[i].min(next[i])))
        .collect()
}
