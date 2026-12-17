//! One open file: its buffer, its view in a tab, and what it was loaded from.

use crate::AppMsg;
use crate::editor::{self, TAB_WIDTH, line_text};
use crate::highlight::{self, Kind, Lang};
use crate::theme::Palette;
use crate::view::{EditorView, LineNumbers};
use relm4::adw::{self, prelude::*};
use relm4::gtk::{self, gdk, glib};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Space between the gutter and the text, and right of the text.
const TEXT_PAD: i32 = 12;
const OCCURRENCE_TAG: &str = "occurrence";
const FOUND_TAG: &str = "found";

pub struct Doc {
    pub page: adw::TabPage,
    pub view: EditorView,
    pub buffer: gtk::TextBuffer,
    path: Rc<RefCell<Option<PathBuf>>>,
    /// `None` leaves the text uncoloured.
    lang: Rc<Cell<Option<Lang>>>,
}

impl Doc {
    /// An empty untitled document in a new tab at the end of `tabs`.
    pub fn new(tabs: &adw::TabView, palette: Palette, sender: relm4::Sender<AppMsg>) -> Self {
        let buffer = gtk::TextBuffer::new(Some(&tag_table(&palette)));
        let view = EditorView::new(&buffer, palette);
        view.add_css_class("rite");
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        view.set_left_margin(TEXT_PAD);
        view.set_right_margin(TEXT_PAD);
        let scroller = gtk::ScrolledWindow::builder().child(&view).vexpand(true).build();
        LineNumbers::attach(&view, &scroller);
        let page = tabs.append(&scroller);

        let doc = Self {
            page,
            view,
            buffer,
            path: Rc::default(),
            lang: Rc::new(Cell::new(Some(Lang::Markdown))),
        };
        doc.scroll_past_end(&scroller);
        doc.highlight_edits();
        doc.highlight_occurrences();
        doc.handle_keys();
        doc.retitle();

        let page = doc.page.clone();
        doc.buffer.connect_modified_changed(glib::clone!(#[strong] sender, move |_| {
            sender.emit(AppMsg::Retitle(page.clone()));
        }));
        doc.buffer.connect_changed(move |_| sender.emit(AppMsg::Edited));
        doc
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.path.borrow().clone()
    }

    pub fn name(&self) -> String {
        self.path
            .borrow()
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or("untitled".to_string(), |n| n.to_string_lossy().into_owned())
    }

    pub fn dirty(&self) -> bool {
        self.buffer.is_modified()
    }

    /// Untitled and never typed in.
    pub fn untouched(&self) -> bool {
        self.path.borrow().is_none() && !self.dirty() && self.buffer.char_count() == 0
    }

    /// Shows the name in the tab, with a dot while there are unsaved changes.
    pub fn retitle(&self) {
        let name = self.name();
        self.page.set_title(&if self.dirty() { format!("● {name}") } else { name });
        let path = self.path.borrow();
        self.page.set_tooltip(&path.as_ref().map_or(String::new(), |p| p.display().to_string()));
    }

    /// Loads `path`; a missing file gives an empty document that will be
    /// created on save. Returns the error when the file cannot be read.
    pub fn load(&self, path: PathBuf) -> Result<(), String> {
        let mut result = Ok(());
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t.replace('\t', &" ".repeat(TAB_WIDTH)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => {
                eprintln!("rite: cannot read {}: {e}", path.display());
                result = Err(format!("Cannot read {}: {e}", path.display()));
                String::new()
            }
        };
        // Set first, so the new text is highlighted as it goes in.
        self.lang.set(highlight::detect(Some(&path), text.lines().next().unwrap_or_default()));
        *self.path.borrow_mut() = Some(path);
        // Loading is not an edit to undo.
        self.buffer.begin_irreversible_action();
        self.buffer.set_text(&text);
        self.buffer.end_irreversible_action();
        self.buffer.place_cursor(&self.buffer.start_iter());
        self.buffer.set_modified(false);
        self.retitle();
        result
    }

    /// Saves to the document's path, which the caller makes sure exists.
    pub fn save(&self) -> Result<(), String> {
        let Some(path) = self.path() else { return Ok(()) };
        let (start, end) = self.buffer.bounds();
        let mut text = self.buffer.text(&start, &end, true).to_string();
        if !text.ends_with('\n') {
            text.push('\n');
        }
        std::fs::write(&path, text).map_err(|e| {
            eprintln!("rite: cannot write {}: {e}", path.display());
            format!("Save failed: {e}")
        })?;
        self.buffer.set_modified(false);
        Ok(())
    }

    /// Gives the document a new file, which may change its language.
    pub fn set_path(&self, path: PathBuf) {
        *self.path.borrow_mut() = Some(path);
        let lang = detect(&self.buffer, self.path.borrow().as_deref());
        if self.lang.replace(lang) != lang {
            highlight_lines(&self.buffer, lang, 0, self.buffer.line_count() - 1);
        }
        self.retitle();
    }

    /// Shows every case-insensitive match of `query`; returns how many there are.
    pub fn show_found(&self, query: &str) -> usize {
        let (start, end) = self.buffer.bounds();
        self.buffer.remove_tag_by_name(FOUND_TAG, &start, &end);
        let mut count = 0;
        for (from, to) in matches(&self.buffer, query, gtk::TextSearchFlags::CASE_INSENSITIVE) {
            self.buffer.apply_tag_by_name(FOUND_TAG, &from, &to);
            count += 1;
        }
        count
    }

    /// Selects the next (or previous) match of `query` relative to the
    /// cursor, wrapping around, and scrolls it to the middle of the view.
    pub fn find(&self, query: &str, forward: bool) {
        if query.is_empty() {
            return;
        }
        let flags = gtk::TextSearchFlags::CASE_INSENSITIVE;
        let cursor = self.buffer.iter_at_mark(&self.buffer.get_insert());
        let (lo, hi) = self.buffer.selection_bounds().unwrap_or((cursor, cursor));
        let (start, end) = self.buffer.bounds();
        let found = if forward {
            hi.forward_search(query, flags, None).or_else(|| start.forward_search(query, flags, None))
        } else {
            lo.backward_search(query, flags, None).or_else(|| end.backward_search(query, flags, None))
        };
        if let Some((from, to)) = found {
            self.buffer.select_range(&to, &from);
            self.view.scroll_to_mark(&self.buffer.get_insert(), 0.0, true, 0.0, 0.5);
        }
    }

    /// Lets the last line scroll up to the top of the view.
    fn scroll_past_end(&self, scroller: &gtk::ScrolledWindow) {
        let view = self.view.clone();
        scroller.vadjustment().connect_page_size_notify(move |adjustment| {
            let margin = adjustment.page_size() as i32 - view.row_height() * 2;
            if view.bottom_margin() != margin.max(0) {
                view.set_bottom_margin(margin.max(0));
            }
        });
    }

    /// Re-highlights the lines each edit touches.
    fn highlight_edits(&self) {
        // Lines touched since the last `changed`, which fires after the edit is done.
        let touched: Rc<Cell<Option<(i32, i32)>>> = Rc::default();
        let touch = |touched: &Cell<Option<(i32, i32)>>, from: i32, to: i32| {
            touched.set(Some(touched.get().map_or((from, to), |(a, b)| (a.min(from), b.max(to)))));
        };
        self.buffer.connect_insert_text(glib::clone!(#[strong] touched, move |_, at, text| {
            let line = at.line();
            touch(&touched, line, line + text.matches('\n').count() as i32);
        }));
        self.buffer.connect_delete_range(glib::clone!(#[strong] touched, move |_, from, _| {
            touch(&touched, from.line(), from.line());
        }));
        let (path, lang) = (self.path.clone(), self.lang.clone());
        self.buffer.connect_changed(move |buffer| {
            let Some((from, to)) = touched.take() else { return };
            // Without an extension, the shebang on the first line names the language.
            if from == 0 && path.borrow().as_ref().is_some_and(|p| p.extension().is_none()) {
                let new = detect(buffer, path.borrow().as_deref());
                if lang.replace(new) != new {
                    highlight_lines(buffer, new, 0, buffer.line_count() - 1);
                    return;
                }
            }
            highlight_lines(buffer, lang.get(), from, to);
        });
    }

    /// Marks other occurrences of the selected text, when it is a single line.
    fn highlight_occurrences(&self) {
        let pending = Rc::new(Cell::new(false));
        self.buffer.connect_mark_set(move |buffer, _, mark| {
            if (*mark != buffer.get_insert() && *mark != buffer.selection_bound()) || pending.replace(true) {
                return;
            }
            // Once per main loop turn: a selection moves both of its marks.
            glib::idle_add_local_once(glib::clone!(#[weak] buffer, #[strong] pending, move || {
                pending.set(false);
                let (start, end) = buffer.bounds();
                buffer.remove_tag_by_name(OCCURRENCE_TAG, &start, &end);
                let Some((from, to)) = buffer.selection_bounds() else { return };
                let needle = buffer.text(&from, &to, true);
                if needle.contains('\n') {
                    return;
                }
                for (a, b) in matches(&buffer, &needle, gtk::TextSearchFlags::TEXT_ONLY) {
                    if a != from {
                        buffer.apply_tag_by_name(OCCURRENCE_TAG, &a, &b);
                    }
                }
            }));
        });
    }

    fn handle_keys(&self) {
        let keys = gtk::EventControllerKey::new();
        // Ahead of the view's own key handling.
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let (view, buffer, lang) = (self.view.clone(), self.buffer.clone(), self.lang.clone());
        keys.connect_key_pressed(move |_, key, _, state| {
            let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
            let alt = state.contains(gdk::ModifierType::ALT_MASK);
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
            let markdown = lang.get() == Some(Lang::Markdown);
            match key {
                gdk::Key::Return | gdk::Key::KP_Enter if !ctrl && !alt => {
                    editor::enter_with_indent(&buffer, markdown)
                }
                // Markdown list items move by a list level instead of a tab.
                gdk::Key::ISO_Left_Tab | gdk::Key::Tab if shift && !ctrl => {
                    let width = markdown.then(|| editor::list_step(&buffer, false)).flatten();
                    editor::shift_indent(&buffer, false, width.unwrap_or(TAB_WIDTH));
                }
                gdk::Key::Tab if !ctrl => {
                    let list = markdown.then(|| editor::list_step(&buffer, true)).flatten();
                    if buffer.has_selection() || list.is_some() {
                        editor::shift_indent(&buffer, true, list.unwrap_or(TAB_WIDTH));
                    } else {
                        buffer.insert_interactive_at_cursor(&" ".repeat(TAB_WIDTH), true);
                    }
                }
                gdk::Key::Up | gdk::Key::Down if alt && !ctrl => editor::move_lines(&buffer, key == gdk::Key::Up),
                // Up on the first row goes to the start, Down on the last row to the end.
                gdk::Key::Up | gdk::Key::Down if !ctrl && !alt => {
                    let up = key == gdk::Key::Up;
                    let cursor = buffer.iter_at_mark(&buffer.get_insert());
                    let edge = if up { buffer.start_iter() } else { buffer.end_iter() };
                    if view.iter_location(&cursor).y() != view.iter_location(&edge).y() || cursor == edge {
                        return glib::Propagation::Proceed;
                    }
                    if shift {
                        buffer.move_mark(&buffer.get_insert(), &edge);
                    } else {
                        buffer.place_cursor(&edge);
                    }
                }
                gdk::Key::BackSpace if ctrl => editor::delete_word(&buffer),
                gdk::Key::y if ctrl => buffer.redo(),
                // Ctrl+D does nothing.
                gdk::Key::d if ctrl => {}
                _ => {
                    let typed = key.to_unicode().filter(|_| !ctrl && !alt);
                    if !typed.is_some_and(|c| editor::insert_char(&buffer, c, markdown)) {
                        return glib::Propagation::Proceed;
                    }
                }
            }
            view.scroll_mark_onscreen(&buffer.get_insert());
            glib::Propagation::Stop
        });
        self.view.add_controller(keys);
    }
}

/// Text tags for the syntax colours and the match highlights.
fn tag_table(p: &Palette) -> gtk::TextTagTable {
    let table = gtk::TextTagTable::new();
    for kind in Kind::ALL {
        table.add(&gtk::TextTag::builder().name(kind.tag()).foreground_rgba(&kind.color(p).rgba(1.0)).build());
    }
    let occurrence = p.foreground.rgba(0.2);
    table.add(&gtk::TextTag::builder().name(OCCURRENCE_TAG).background_rgba(&occurrence).build());
    let found = gdk::RGBA::new(0xf5 as f32 / 255.0, 0xc5 as f32 / 255.0, 0x42 as f32 / 255.0, 0.4);
    table.add(&gtk::TextTag::builder().name(FOUND_TAG).background_rgba(&found).build());
    table
}

/// Untitled documents are assumed to be markdown.
fn detect(buffer: &gtk::TextBuffer, path: Option<&Path>) -> Option<Lang> {
    match path {
        Some(path) => highlight::detect(Some(path), &line_text(buffer, 0).unwrap_or_default()),
        None => Some(Lang::Markdown),
    }
}

/// Recolours lines `from..=to`.
fn highlight_lines(buffer: &gtk::TextBuffer, lang: Option<Lang>, from: i32, to: i32) {
    for line in from..=to {
        let (Some(start), Some(text)) = (buffer.iter_at_line(line), line_text(buffer, line)) else { break };
        let mut end = start;
        end.forward_chars(text.chars().count() as i32);
        for kind in Kind::ALL {
            buffer.remove_tag_by_name(kind.tag(), &start, &end);
        }
        let Some(lang) = lang else { continue };
        // Byte offsets in the line, to iterators.
        let at = |byte: usize| {
            let mut byte = byte.min(text.len());
            while !text.is_char_boundary(byte) {
                byte += 1;
            }
            let mut it = start;
            it.forward_chars(text[..byte].chars().count() as i32);
            it
        };
        for (range, kind) in highlight::line(lang, &text) {
            buffer.apply_tag_by_name(kind.tag(), &at(range.start), &at(range.end));
        }
    }
}

/// Every non-overlapping occurrence of `needle`.
fn matches(buffer: &gtk::TextBuffer, needle: &str, flags: gtk::TextSearchFlags) -> Vec<(gtk::TextIter, gtk::TextIter)> {
    let mut out = Vec::new();
    if needle.is_empty() {
        return out;
    }
    let mut at = buffer.start_iter();
    while let Some((from, to)) = at.forward_search(needle, flags, None) {
        out.push((from, to));
        at = to;
    }
    out
}
