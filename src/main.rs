mod config;
mod doc;
mod editor;
mod highlight;
mod theme;
mod view;

use config::Config;
use doc::Doc;
use relm4::actions::{RelmAction, RelmActionGroup};
use relm4::adw::{self, prelude::*};
use relm4::gtk::{self, gdk, gio, glib};
use relm4::{Component, ComponentController, ComponentParts, ComponentSender, RelmWidgetExt, SimpleComponent};
use std::cell::OnceCell;
use std::path::PathBuf;
use theme::Palette;

const APP_ID: &str = "io.github.moeenn.Rite";

thread_local! {
    /// Reaches the window from the application's `open` handler.
    static INPUT: OnceCell<relm4::Sender<AppMsg>> = const { OnceCell::new() };
}

relm4::new_action_group!(WindowActions, "win");
relm4::new_stateless_action!(OpenAction, WindowActions, "open");
relm4::new_stateless_action!(SaveAction, WindowActions, "save");
relm4::new_stateless_action!(NewTabAction, WindowActions, "new-tab");
relm4::new_stateless_action!(CloseTabAction, WindowActions, "close-tab");
relm4::new_stateless_action!(FindAction, WindowActions, "find");

fn main() {
    // GApplication keeps a single instance: a later `rite` hands its files
    // (and its activation token, for focus) to the running one over D-Bus.
    let app = adw::Application::new(Some(APP_ID), gio::ApplicationFlags::HANDLES_OPEN);
    app.connect_open(|app, files, _| {
        let paths = files.iter().filter_map(|f| f.path()).collect();
        INPUT.with(|input| input.get().map(|input| input.emit(AppMsg::Open(paths))));
        app.activate();
    });
    app.connect_activate(|app| {
        if let Some(window) = app.active_window() {
            window.present();
        }
    });
    app.set_accels_for_action("win.open", &["<Control>o"]);
    app.set_accels_for_action("win.save", &["<Control>s"]);
    app.set_accels_for_action("win.new-tab", &["<Control>t", "<Control>n"]);
    app.set_accels_for_action("win.close-tab", &["<Control>w"]);
    app.set_accels_for_action("win.find", &["<Control>f"]);

    // Registering runs `startup` here, or finds another `rite` to hand the
    // files to. `RelmApp` is not used: it builds the window on a `startup`
    // still to come, and after handing over it would wait for an event that
    // never comes.
    if let Err(e) = app.register(gio::Cancellable::NONE) {
        eprintln!("rite: cannot start: {e}");
        std::process::exit(1);
    }
    if !app.is_remote() {
        let window = App::builder().launch(config::load()).detach();
        app.add_window(window.widget());
    }
    app.run();
}

struct App {
    window: adw::ApplicationWindow,
    tabs: adw::TabView,
    toasts: adw::ToastOverlay,
    search: gtk::SearchEntry,
    /// One per tab, in no particular order; the tab view keeps the order.
    docs: Vec<Doc>,
    palette: Palette,
    /// The find bar is shown.
    searching: bool,
    /// The find bar's query; kept while the bar is closed.
    query: String,
    /// Matches of `query` in the shown document.
    found: usize,
}

#[derive(Debug)]
pub enum AppMsg {
    /// Files to open, from the command line, a drop or another `rite` invocation.
    Open(Vec<PathBuf>),
    ShowOpenDialog,
    NewTab,
    Save,
    /// The file picked for the untitled document in this tab.
    SaveAs(adw::TabPage, PathBuf),
    /// Closes the shown tab, asking first if it has unsaved changes.
    CloseTab,
    /// The tab view waits to hear whether this tab may close.
    CloseRequested(adw::TabPage),
    CloseConfirmed(adw::TabPage, bool),
    /// The window manager asked to close the window (Alt+F4, title bar button).
    CloseWindow,
    /// Quit, even with unsaved changes.
    Quit,
    /// The document in this tab was saved or edited since.
    Retitle(adw::TabPage),
    Edited,
    TabSwitched,
    Find,
    FindChanged(String),
    /// Select the next (true) or previous match.
    FindNext(bool),
    FindClosed,
}

#[relm4::component]
impl SimpleComponent for App {
    type Init = Config;
    type Input = AppMsg;
    type Output = ();

    view! {
        adw::ApplicationWindow {
            set_default_size: (config.window_width as i32, config.window_height as i32),
            #[watch]
            set_title: Some(&model.title()),
            // Unsaved changes are confirmed before quitting; see `AppMsg::CloseWindow`.
            connect_close_request[sender] => move |_| {
                sender.input(AppMsg::CloseWindow);
                glib::Propagation::Stop
            },

            #[local_ref]
            toasts -> adw::ToastOverlay {
                #[wrap(Some)]
                set_child = &adw::ToolbarView {
                    add_top_bar = &adw::HeaderBar {
                        pack_start = &gtk::Button {
                            set_icon_name: "document-open-symbolic",
                            set_tooltip: "Open (Ctrl+O)",
                            connect_clicked => AppMsg::ShowOpenDialog,
                        },
                        pack_start = &gtk::Button {
                            set_icon_name: "tab-new-symbolic",
                            set_tooltip: "New Tab (Ctrl+T)",
                            connect_clicked => AppMsg::NewTab,
                        },
                        #[wrap(Some)]
                        set_title_widget = &adw::WindowTitle {
                            #[watch]
                            set_title: &model.title(),
                            #[watch]
                            set_subtitle: &model.subtitle(),
                        },
                        pack_end = &gtk::Button {
                            set_icon_name: "edit-find-symbolic",
                            set_tooltip: "Find (Ctrl+F)",
                            connect_clicked => AppMsg::Find,
                        },
                        pack_end = &gtk::Button {
                            set_icon_name: "document-save-symbolic",
                            set_tooltip: "Save (Ctrl+S)",
                            connect_clicked => AppMsg::Save,
                        },
                    },
                    add_top_bar = &adw::TabBar {
                        set_view: Some(&tabs),
                        set_autohide: false,
                    },
                    set_content: Some(&tabs),
                    add_bottom_bar = &gtk::SearchBar {
                        #[watch]
                        set_search_mode: model.searching,
                        connect_entry: &search,
                        set_show_close_button: true,
                        connect_search_mode_enabled_notify[sender] => move |bar| {
                            if !bar.is_search_mode() {
                                sender.input(AppMsg::FindClosed);
                            }
                        },

                        #[wrap(Some)]
                        set_child = &gtk::Box {
                            set_spacing: 6,
                            append: &search,
                            append = &gtk::Label {
                                add_css_class: "dim-label",
                                set_width_chars: 9,
                                #[watch]
                                set_label: &model.found_label(),
                            },
                            append = &gtk::Button {
                                set_icon_name: "go-up-symbolic",
                                set_tooltip: "Previous Match (Shift+Enter)",
                                connect_clicked => AppMsg::FindNext(false),
                            },
                            append = &gtk::Button {
                                set_icon_name: "go-down-symbolic",
                                set_tooltip: "Next Match (Enter)",
                                connect_clicked => AppMsg::FindNext(true),
                            },
                        },
                    },
                },
            },
        }
    }

    fn init(config: Config, root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let palette = theme::load();
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        relm4::set_global_css(&css(&config, &palette));

        let tabs = adw::TabView::new();
        // Not Ctrl+Home / Ctrl+End and their Shift variants, which belong to the editor.
        tabs.set_shortcuts(
            adw::TabViewShortcuts::CONTROL_TAB
                | adw::TabViewShortcuts::CONTROL_SHIFT_TAB
                | adw::TabViewShortcuts::CONTROL_PAGE_UP
                | adw::TabViewShortcuts::CONTROL_PAGE_DOWN
                | adw::TabViewShortcuts::ALT_DIGITS
                | adw::TabViewShortcuts::ALT_ZERO,
        );
        tabs.connect_close_page(glib::clone!(#[strong] sender, move |_, page| {
            sender.input(AppMsg::CloseRequested(page.clone()));
            glib::Propagation::Stop
        }));
        tabs.connect_selected_page_notify(glib::clone!(#[strong] sender, move |_| {
            sender.input(AppMsg::TabSwitched);
        }));

        let search = gtk::SearchEntry::builder().placeholder_text("Find").hexpand(true).build();
        search.connect_search_changed(glib::clone!(#[strong] sender, move |entry| {
            sender.input(AppMsg::FindChanged(entry.text().into()));
        }));
        search.connect_activate(glib::clone!(#[strong] sender, move |_| sender.input(AppMsg::FindNext(true))));
        search.connect_next_match(glib::clone!(#[strong] sender, move |_| sender.input(AppMsg::FindNext(true))));
        search.connect_previous_match(glib::clone!(#[strong] sender, move |_| {
            sender.input(AppMsg::FindNext(false));
        }));
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(#[strong] sender, move |_, key, _, state| {
            if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter) && state.contains(gdk::ModifierType::SHIFT_MASK) {
                sender.input(AppMsg::FindNext(false));
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        search.add_controller(keys);

        INPUT.with(|input| input.set(sender.input_sender().clone()).ok());

        let toasts = adw::ToastOverlay::new();
        let mut model = App {
            window: root.clone(),
            tabs: tabs.clone(),
            toasts: toasts.clone(),
            search: search.clone(),
            docs: Vec::new(),
            palette,
            searching: false,
            query: String::new(),
            found: 0,
        };
        let widgets = view_output!();

        // Escape closes the find bar, also from the editor.
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(#[strong] sender, move |_, key, _, _| {
            if key == gdk::Key::Escape {
                sender.input(AppMsg::FindClosed);
            }
            glib::Propagation::Proceed
        }));
        root.add_controller(keys);

        // Ahead of the editor, which would insert a dropped file's URI as text.
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        drop.set_propagation_phase(gtk::PropagationPhase::Capture);
        drop.connect_drop(glib::clone!(#[strong] sender, move |_, value, _, _| {
            let Ok(files) = value.get::<gdk::FileList>() else { return false };
            sender.input(AppMsg::Open(files.files().iter().filter_map(|f| f.path()).collect()));
            true
        }));
        root.add_controller(drop);

        let mut actions = RelmActionGroup::<WindowActions>::new();
        let input = |message: fn() -> AppMsg| {
            let sender = sender.clone();
            move |_: &gio::SimpleAction| sender.input(message())
        };
        actions.add_action(RelmAction::<OpenAction>::new_stateless(input(|| AppMsg::ShowOpenDialog)));
        actions.add_action(RelmAction::<SaveAction>::new_stateless(input(|| AppMsg::Save)));
        actions.add_action(RelmAction::<NewTabAction>::new_stateless(input(|| AppMsg::NewTab)));
        actions.add_action(RelmAction::<CloseTabAction>::new_stateless(input(|| AppMsg::CloseTab)));
        actions.add_action(RelmAction::<FindAction>::new_stateless(input(|| AppMsg::Find)));
        actions.register_for_widget(&root);

        // Files on the command line arrive through `open` and replace this
        // tab while it stays untouched.
        model.add_tab(&sender);
        ComponentParts { model, widgets }
    }

    fn update(&mut self, message: AppMsg, sender: ComponentSender<Self>) {
        match message {
            AppMsg::Open(paths) => {
                for path in paths {
                    self.open(path, &sender);
                }
            }
            AppMsg::ShowOpenDialog => {
                let dialog = gtk::FileDialog::new();
                if let Some(dir) = self.current().and_then(Doc::path).and_then(|p| p.parent().map(gio::File::for_path)) {
                    dialog.set_initial_folder(Some(&dir));
                }
                dialog.open_multiple(Some(&self.window), gio::Cancellable::NONE, move |files| {
                    let Ok(files) = files else { return };
                    let paths = files.iter::<gio::File>().flatten().filter_map(|f| f.path()).collect();
                    sender.input(AppMsg::Open(paths));
                });
            }
            AppMsg::NewTab => self.add_tab(&sender),
            AppMsg::Save => {
                let Some(doc) = self.current() else { return };
                if doc.path().is_some() {
                    let result = doc.save();
                    self.report(result);
                    return;
                }
                let page = doc.page.clone();
                let dialog = gtk::FileDialog::builder().initial_name("untitled.md").build();
                dialog.save(Some(&self.window), gio::Cancellable::NONE, move |file| {
                    if let Some(path) = file.ok().and_then(|f| f.path()) {
                        sender.input(AppMsg::SaveAs(page, path));
                    }
                });
            }
            AppMsg::SaveAs(page, path) => {
                let Some(doc) = self.doc(&page) else { return };
                doc.set_path(path);
                let result = doc.save();
                self.report(result);
            }
            AppMsg::CloseTab => {
                if let Some(page) = self.tabs.selected_page() {
                    self.tabs.close_page(&page);
                }
            }
            AppMsg::CloseRequested(page) => {
                let Some(doc) = self.doc(&page).filter(|d| d.dirty()) else {
                    return self.finish_close(&page);
                };
                let dialog = adw::AlertDialog::new(
                    Some("Close Without Saving?"),
                    Some(&format!("\u{201c}{}\u{201d} has unsaved changes. Closing it will lose them.", doc.name())),
                );
                dialog.add_responses(&[("cancel", "_Cancel"), ("close", "_Close Without Saving")]);
                dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                dialog.choose(Some(&self.window), gio::Cancellable::NONE, move |response| {
                    sender.input(AppMsg::CloseConfirmed(page, response == "close"));
                });
            }
            AppMsg::CloseConfirmed(page, true) => self.finish_close(&page),
            AppMsg::CloseConfirmed(page, false) => self.tabs.close_page_finish(&page, false),
            AppMsg::CloseWindow => {
                let dirty: Vec<String> = self.docs.iter().filter(|d| d.dirty()).map(Doc::name).collect();
                let body = match dirty.as_slice() {
                    [] => return self.quit(),
                    [name] => format!("\u{201c}{name}\u{201d} has unsaved changes. Quitting will lose them."),
                    names => format!("{} files have unsaved changes. Quitting will lose them.", names.len()),
                };
                let dialog = adw::AlertDialog::new(Some("Quit Without Saving?"), Some(&body));
                dialog.add_responses(&[("cancel", "_Cancel"), ("quit", "_Quit Without Saving")]);
                dialog.set_response_appearance("quit", adw::ResponseAppearance::Destructive);
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                dialog.choose(Some(&self.window), gio::Cancellable::NONE, move |response| {
                    if response == "quit" {
                        sender.input(AppMsg::Quit);
                    }
                });
            }
            AppMsg::Quit => self.quit(),
            AppMsg::Retitle(page) => {
                if let Some(doc) = self.doc(&page) {
                    doc.retitle();
                }
            }
            AppMsg::Edited => self.refresh_found(),
            AppMsg::TabSwitched => {
                if let Some(doc) = self.current() {
                    doc.view.grab_focus();
                }
                self.refresh_found();
            }
            AppMsg::Find => {
                // Start from the selected text, if it is a single line.
                if let Some((from, to)) = self.current().and_then(|d| d.buffer.selection_bounds()) {
                    let selected = from.buffer().text(&from, &to, true);
                    if !selected.contains('\n') {
                        self.search.set_text(&selected);
                    }
                }
                self.searching = true;
                // After the bar is shown, which focuses the entry.
                let search = self.search.clone();
                glib::idle_add_local_once(move || {
                    search.grab_focus();
                    search.select_region(0, -1);
                });
            }
            AppMsg::FindChanged(query) => {
                self.query = query;
                self.refresh_found();
            }
            AppMsg::FindNext(forward) => {
                if let Some(doc) = self.current() {
                    doc.find(&self.query, forward);
                }
            }
            AppMsg::FindClosed => {
                if !std::mem::take(&mut self.searching) {
                    return;
                }
                for doc in &self.docs {
                    doc.show_found("");
                }
                if let Some(doc) = self.current() {
                    doc.view.grab_focus();
                }
            }
        }
    }
}

impl App {
    fn doc(&self, page: &adw::TabPage) -> Option<&Doc> {
        self.docs.iter().find(|d| d.page == *page)
    }

    /// The document in the shown tab.
    fn current(&self) -> Option<&Doc> {
        self.doc(&self.tabs.selected_page()?)
    }

    fn title(&self) -> String {
        self.current().map_or_else(|| "Rite".to_string(), Doc::name)
    }

    /// The shown document's folder, with the home folder as `~`.
    fn subtitle(&self) -> String {
        let Some(dir) = self.current().and_then(Doc::path).and_then(|p| p.parent().map(PathBuf::from)) else {
            return String::new();
        };
        match config::home_dir().and_then(|home| dir.strip_prefix(home).ok().map(PathBuf::from)) {
            Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Some(rest) => format!("~/{}", rest.display()),
            None => dir.display().to_string(),
        }
    }

    fn found_label(&self) -> String {
        if self.query.is_empty() { String::new() } else { format!("{} found", self.found) }
    }

    fn refresh_found(&mut self) {
        if self.searching {
            self.found = self.current().map_or(0, |d| d.show_found(&self.query));
        }
    }

    fn add_tab(&mut self, sender: &ComponentSender<Self>) {
        let doc = Doc::new(&self.tabs, self.palette, sender.input_sender().clone());
        self.tabs.set_selected_page(&doc.page);
        doc.view.grab_focus();
        self.docs.push(doc);
    }

    fn open(&mut self, path: PathBuf, sender: &ComponentSender<Self>) {
        if let Some(doc) = self.docs.iter().find(|d| d.path().as_ref() == Some(&path)) {
            self.tabs.set_selected_page(&doc.page);
            return;
        }
        // Reuse an untouched untitled tab instead of leaving it behind.
        if !self.current().is_some_and(Doc::untouched) {
            self.add_tab(sender);
        }
        let Some(doc) = self.current() else { return };
        let result = doc.load(path);
        self.report(result);
    }

    /// Lets the tab close; closing the last one closes the window.
    fn finish_close(&mut self, page: &adw::TabPage) {
        self.docs.retain(|d| d.page != *page);
        self.tabs.close_page_finish(page, true);
        if self.docs.is_empty() {
            self.quit();
        }
    }

    fn quit(&self) {
        if let Some(app) = self.window.application() {
            app.quit();
        }
    }

    fn report(&self, result: Result<(), String>) {
        if let Err(e) = result {
            self.toasts.add_toast(adw::Toast::new(&e));
        }
    }
}

/// The editor's font and colours.
fn css(config: &Config, p: &Palette) -> String {
    format!(
        r#"
textview.rite, textview.rite text {{
    background-color: {bg};
    color: {fg};
    caret-color: {fg};
}}
textview.rite {{
    font-family: "{font}";
    font-size: {size}pt;
    line-height: {line_height};
}}
textview.rite text selection {{
    background-color: {selection};
    color: {fg};
}}
"#,
        bg = p.background.css(),
        fg = p.foreground.css(),
        selection = p.selection.css(),
        font = config.font_name.replace('\\', "\\\\").replace('"', "\\\""),
        size = config.font_size.points(),
        line_height = config.line_height,
    )
}
