//! The Start Page: what Studio shows when no place is open. One scrolling
//! page holds everything: template cards for a new place, the experiences
//! recently opened from Roblox, My Experiences, Shared with Me, one section
//! per group, and the files opened from disk. The search box filters all of
//! it; the sidebar jumps to a section; headers collapse. Plus an open-by-ID
//! box. Picking
//! anything opens it and the editor takes over; File > Close Place comes
//! back here.
//!
//! Lists load on their own threads (as cloud_ui.rs does) through the same
//! CloudApi; opening goes through `Editor::open_cloud` / `PendingAction`, so
//! Team Create prompts, the download cache and offline reopen behave the
//! same as File > Open from Roblox.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

use egui::{Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use rustudio_account::cloud::{fan_out, GroupInfo};
use rustudio_account::{parse_place_ref, CloudApi, CreatorKind, Experience, ExperienceSource};

use crate::app::{Editor, PendingAction};
use crate::cloud_ui::Paged;
use crate::studio_ui::theme;
use template_prefs::{Custom, Entry, TemplatePrefs};
use templates::{Kind, Source, TemplateInfo};

mod builtin;
mod group_cache;
pub mod template_prefs;
#[cfg(test)]
mod studio_diff;
pub mod templates;

type Listing = Option<Result<Vec<Experience>, String>>;

/// Lists carry the load generation they were asked in ([`StartPage::gen`]):
/// one from before a Refresh or account switch is dropped.
enum Msg {
    Page(u64, ExperienceSource, u32, Result<(Vec<Experience>, bool), String>),
    Groups(u64, Result<Vec<GroupInfo>, String>),
    Icon(u64, egui::ColorImage),
    /// Studio's template list (develop `v1/gametemplates`).
    Templates(Result<Vec<TemplateInfo>, String>),
    /// A template's decoded document (built off the UI thread) and how it was sourced.
    TemplatePlace(TemplateInfo, Result<rustudio_core::doc::Document, String>, String),
    /// One of the person's templates, read from its stored file.
    /// (key, name, the place file)
    CustomPlace(String, String, Result<rustudio_core::doc::Document, String>),
    Done,
}

pub struct StartPage {
    pub visible: bool,
    /// The document that was open when the page came up: another one means
    /// something was opened, so the page goes away.
    pub doc_id: u64,
    /// Sections the person folded away (by key: recent, mine, shared,
    /// group:<id>, files).
    collapsed: HashSet<String>,
    /// Card sections opened past their first two rows ("Show all").
    expanded: HashSet<String>,
    /// A sidebar click: scroll that section's header into view.
    jump: Option<String>,
    /// Currently highlighted sidebar destination ("home", "recent", "files", "mine", "shared", "group:<id>").
    active_nav: String,
    search: String,
    url: String,
    url_error: Option<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    jobs: usize,
    /// Bumped by every (re)load of the lists.
    gen: u64,
    lists: HashMap<ExperienceSource, Paged>,
    groups: Option<Result<Vec<GroupInfo>, String>>,
    icons: HashMap<u64, egui::TextureHandle>,
    icons_asked: HashSet<u64>,
    /// Whether the lists were loaded for a signed-in session yet.
    loaded_signed_in: bool,
    /// Studio's templates in its order: Roblox's list once it arrives,
    /// the measured one until then (or offline).
    templates: Vec<TemplateInfo>,
    templates_asked: bool,
    /// The Templates tab: None is All.
    template_tab: Option<Kind>,
    /// The template whose place is being fetched.
    opening: Option<String>,
    /// A fetched and decoded template place, for the editor to open.
    opened: Option<(TemplateInfo, Result<rustudio_core::doc::Document, String>, String)>,
    opened_custom: Option<(String, String, Result<rustudio_core::doc::Document, String>)>,
    /// A template just opened: its preview is taken from the 3D view once
    /// the place has loaded (key, document, when it opened).
    tpl_capture: Option<(String, u64, std::time::Instant)>,
    /// A preview being saved off the UI thread: (key, the picture or why not).
    tpl_preview_rx: Option<Receiver<(String, Result<Option<PathBuf>, String>)>>,
    /// Hidden templates, the person's own and the order (templates.json).
    pub tpl: TemplatePrefs,
    /// The "My Templates" tab (template_tab is then ignored).
    tpl_mine: bool,
    /// A template being renamed: (key, text).
    tpl_rename: Option<(String, String)>,
    /// A Remove clicked once: the second click removes.
    tpl_remove: Option<String>,
    /// The last thing a template edit said (text, is an error).
    tpl_note: Option<(String, bool)>,
    /// Custom thumbnails by file.
    tpl_thumbs: HashMap<PathBuf, Option<egui::TextureHandle>>,
}

fn is_stale_default_place_name(name: &str, place_id: u64) -> bool {
    let trimmed = name.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("baseplate")
        || trimmed.contains("'s Place")
        || trimmed.contains("\u{2019}s Place")
        || trimmed == format!("Place {place_id}")
}

impl StartPage {
    /// Drops the lists of the previous account (account switch); they load
    /// again for the new one.
    pub fn forget_lists(&mut self) {
        self.lists.clear();
        self.groups = None;
        self.loaded_signed_in = false;
        self.gen += 1;
    }

    /// Updates any loaded Experience entries matching `universe_id` in place
    /// so Start Page lists reflect an experience rename immediately.
    pub fn rename_experience(&mut self, universe_id: u64, new_name: &str) {
        let trimmed = new_name.trim();
        if universe_id == 0 || trimmed.is_empty() {
            return;
        }
        for paged in self.lists.values_mut() {
            if let Some(Ok(list)) = &mut paged.list {
                for exp in list.iter_mut() {
                    if exp.id == universe_id {
                        exp.name = trimmed.to_string();
                    }
                }
            }
        }
    }

    /// Finds a freshly loaded experience name for `universe_id`.
    fn fresh_experience_name(&self, universe_id: u64) -> Option<&str> {
        if universe_id == 0 {
            return None;
        }
        for paged in self.lists.values() {
            if let Some(Ok(list)) = &paged.list {
                for exp in list {
                    if exp.id == universe_id {
                        let name = exp.name.trim();
                        if !name.is_empty() {
                            return Some(name);
                        }
                    }
                }
            }
        }
        None
    }

    /// Finds a freshly loaded experience name for `(universe_id, place_id)`
    /// when `place_id` is that experience's root place.
    fn fresh_root_experience_name(&self, universe_id: u64, place_id: u64) -> Option<&str> {
        if universe_id == 0 || place_id == 0 {
            return None;
        }
        for paged in self.lists.values() {
            if let Some(Ok(list)) = &paged.list {
                for exp in list {
                    if exp.id == universe_id && exp.root_place_id == Some(place_id) {
                        let name = exp.name.trim();
                        if !name.is_empty() {
                            return Some(name);
                        }
                    }
                }
            }
        }
        None
    }

    /// Resolves the best display name for a Recent card, preferring a freshly
    /// loaded experience name for root places over stale default place names.
    pub fn recent_display_name<'a>(&'a self, o: &'a rustudio_account::CloudOrigin) -> &'a str {
        if let Some(exp_name) = self.fresh_root_experience_name(o.universe_id, o.place_id) {
            if !is_stale_default_place_name(exp_name, o.place_id)
                && (is_stale_default_place_name(&o.name, o.place_id) || exp_name != o.name)
            {
                return exp_name;
            }
        }
        if o.root_place_id > 0
            && o.place_id == o.root_place_id
            && is_stale_default_place_name(&o.name, o.place_id)
            && !is_stale_default_place_name(&o.experience, o.place_id)
        {
            return o.experience.as_str();
        }
        if o.name.trim().is_empty() && !o.experience.trim().is_empty() {
            return o.experience.as_str();
        }
        o.name.as_str()
    }
}

impl Default for StartPage {
    fn default() -> Self {
        let (tx, rx) = channel();
        StartPage {
            visible: false,
            doc_id: 0,
            collapsed: HashSet::new(),
            expanded: HashSet::new(),
            jump: None,
            active_nav: "home".into(),
            search: String::new(),
            url: String::new(),
            url_error: None,
            tx,
            rx,
            jobs: 0,
            gen: 0,
            lists: HashMap::new(),
            groups: None,
            icons: HashMap::new(),
            icons_asked: HashSet::new(),
            loaded_signed_in: false,
            templates: templates::measured(),
            templates_asked: false,
            template_tab: None,
            opening: None,
            opened: None,
            opened_custom: None,
            tpl_capture: None,
            tpl_preview_rx: None,
            tpl: TemplatePrefs::load(),
            tpl_mine: false,
            tpl_rename: None,
            tpl_remove: None,
            tpl_note: None,
            tpl_thumbs: HashMap::new(),
        }
    }
}

/// What a click on the page asks for (applied after drawing).
enum Do {
    Jump(String),
    Toggle(String),
    ShowAll(String),
    Template(TemplateInfo),
    TemplateTab(Option<Kind>),
    TemplateMine,
    TemplateCustom(Custom),
    TemplateHide(String, bool),
    TemplateMove(String, String, bool),
    TemplateAdd,
    TemplateRename(String, String),
    TemplateThumb(String),
    TemplateReplace(String),
    TemplateRemove(String),
    TemplateRestore,
    OpenFile(Option<PathBuf>),
    OpenFolder,
    Cloud(u64, bool),
    Forget(u64),
    ForgetFile(PathBuf),
    Refresh,
    More(ExperienceSource),
    Account,
    Settings,
    Copy(String),
}

const MIN_CARD_W: f32 = 162.0;
const MAX_CARD_W: f32 = 220.0;
const THUMB_H: f32 = 118.0;
const CARD_H: f32 = THUMB_H + 54.0;
const GAP: f32 = 14.0;

// Start Page palette (deep slate chrome + elevated cards + vibrant blue accent).


impl StartPage {
    fn api(ed_client: Option<rustudio_core::assets::SharedClient>, ep: rustudio_account::Endpoints) -> Option<CloudApi> {
        let session = {
            let g = ed_client.as_ref()?.lock().ok()?;
            g.as_ref()?.session.downloader()
        };
        Some(CloudApi::new(session, ep, None))
    }

    fn spawn(
        &mut self,
        client: Option<rustudio_core::assets::SharedClient>,
        ep: rustudio_account::Endpoints,
        f: impl FnOnce(Option<CloudApi>, &Sender<Msg>) + Send + 'static,
    ) {
        self.jobs += 1;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            f(Self::api(client, ep), &tx);
            let _ = tx.send(Msg::Done);
        });
    }

    fn poll(&mut self, ctx: &egui::Context) -> Vec<Experience> {
        let mut arrived_experiences = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Page(gen, src, page, r) => {
                    if gen != self.gen {
                        continue;
                    }
                    if let Ok((rows, _)) = &r {
                        arrived_experiences.extend(rows.iter().cloned());
                    }
                    if let Some(p) = self.lists.get_mut(&src) {
                        p.arrived(page, r);
                    }
                }
                Msg::Groups(gen, r) => {
                    if gen == self.gen {
                        self.groups_arrived(r);
                    }
                }
                Msg::Icon(u, img) => {
                    let t = ctx.load_texture(format!("start_icon_{u}"), img, egui::TextureOptions::LINEAR);
                    self.icons.insert(u, t);
                }
                Msg::Templates(Ok(list)) => self.templates = list,
                Msg::Templates(Err(_)) => {}
                Msg::TemplatePlace(t, doc, how) => {
                    self.opening = None;
                    self.opened = Some((t, doc, how));
                }
                Msg::CustomPlace(key, name, r) => {
                    self.opening = None;
                    self.opened_custom = Some((key, name, r));
                }
                Msg::Done => self.jobs = self.jobs.saturating_sub(1),
            }
        }
        arrived_experiences
    }

    /// The account's groups: each one's first page is already on its way
    /// (the same job asks for them, [`Editor::start_load_all`]).
    fn groups_arrived(&mut self, r: Result<Vec<GroupInfo>, String>) {
        match r {
            Ok(groups) => {
                let ids: HashSet<u64> = groups.iter().map(|g| g.id).collect();
                self.lists.retain(|s, _| !matches!(s, ExperienceSource::Group(g) if !ids.contains(g)));
                for g in &groups {
                    // A cached list stays until its page 0 replaces it.
                    self.lists.entry(ExperienceSource::Group(g.id)).or_insert_with(|| {
                        let mut p = Paged::fresh();
                        p.next_page();
                        p
                    });
                }
                self.groups = Some(Ok(groups));
            }
            Err(e) => {
                // Offline or refused: the last session's lists stay.
                let cached = self.lists.iter_mut().filter(|(s, _)| matches!(s, ExperienceSource::Group(_)));
                let mut any = false;
                for (_, p) in cached {
                    any = true;
                    p.arrived(0, Err(e.clone()));
                }
                if !any {
                    self.groups = Some(Err(e));
                }
            }
        }
    }

    fn busy(&self) -> bool {
        self.jobs > 0
    }

    /// What New Experience opens: Studio's default template
    /// (FStringStudioDefaultNewTemplatePlaceId, Baseplate).
    fn default_template(&self) -> TemplateInfo {
        let find = |l: &[TemplateInfo]| l.iter().find(|t| t.place_id == templates::DEFAULT_PLACE_ID).cloned();
        find(&self.templates).or_else(|| find(&templates::measured())).expect("Baseplate is in the measured list")
    }

    /// RUSTUDIO_START_PAGE=recent|mine|shared|files|group:<id>: start
    /// scrolled there.
    pub fn open_page(&mut self, name: &str) {
        if matches!(name, "home" | "recent" | "mine" | "shared" | "files") || group_id(name).is_some() {
            self.active_nav = name.to_string();
            self.jump = Some(name.to_string());
        }
    }
}

fn signed_out() -> String {
    "Sign in to Roblox to list your experiences.".into()
}

impl Editor {
    /// Shows the Start Page (startup with nothing to open, File > Close Place).
    pub fn show_start_page(&mut self) {
        self.start.visible = true;
        self.start.doc_id = self.game.doc.id;
        self.start.url_error = None;
    }

    /// Refreshes Start Page experience lists in the background if they have
    /// already been loaded for the signed-in account.
    pub fn refresh_start_page_lists(&mut self) {
        if self.start.loaded_signed_in && self.game.account.signed_in() {
            self.start_load_all();
        }
    }

    fn start_client(&self) -> (Option<rustudio_core::assets::SharedClient>, rustudio_account::Endpoints) {
        (self.game.account.shared_client(), self.cloud.endpoints.clone())
    }

    /// (Re)loads every list: My Experiences, Shared with Me, the groups.
    /// The groups and their lists from the last session show at once (a
    /// disk cache), then one job asks for the groups and each group's first
    /// page, GROUP_FANOUT at a time, each list showing as it arrives.
    fn start_load_all(&mut self) {
        let (client, ep) = self.start_client();
        let uid = self.game.account.user_id();
        let sp = &mut self.start;
        sp.gen += 1;
        let gen = sp.gen;
        sp.icons_asked.clear();
        sp.lists.clear();
        sp.groups = Some(Ok(Vec::new()));
        if let Some(cached) = uid.and_then(group_cache::load) {
            for g in &cached {
                sp.lists.insert(ExperienceSource::Group(g.id), Paged {
                    list: Some(Ok(g.experiences.clone())),
                    page: 0,
                    more: g.more,
                    loading: true,
                    refreshing: true,
                });
            }
            sp.groups = Some(Ok(cached.into_iter().map(|g| g.info()).collect()));
        }
        sp.spawn(client, ep, move |a, tx| {
            let groups = match a.ok_or_else(signed_out).and_then(|a| a.groups().map(|g| (a, g)).map_err(|e| e.0)) {
                Ok(v) => v,
                Err(e) => {
                    let _ = tx.send(Msg::Groups(gen, Err(e)));
                    return;
                }
            };
            let (a, groups) = groups;
            let _ = tx.send(Msg::Groups(gen, Ok(groups.clone())));
            let pages = fan_out(&groups, |g| {
                let src = ExperienceSource::Group(g.id);
                let r = a.experiences_page(src, 0, 25).map_err(|e| e.0);
                let _ = tx.send(Msg::Page(gen, src, 0, r.clone()));
                r
            });
            if let Some(uid) = uid {
                group_cache::save(uid, &groups, &pages);
            }
        });
        self.start_reset_list(ExperienceSource::Mine);
        self.start_reset_list(ExperienceSource::Shared);
    }

    fn start_reset_list(&mut self, src: ExperienceSource) {
        self.start.lists.insert(src, Paged::fresh());
        self.start_load_page(src);
    }

    fn start_load_page(&mut self, src: ExperienceSource) {
        let Some(page) = self.start.lists.get_mut(&src).and_then(Paged::next_page) else { return };
        let (client, ep) = self.start_client();
        let gen = self.start.gen;
        self.start.spawn(client, ep, move |a, tx| {
            let r = a.ok_or_else(signed_out).and_then(|a| a.experiences_page(src, page, 25).map_err(|e| e.0));
            let _ = tx.send(Msg::Page(gen, src, page, r));
        });
    }

    fn start_icons(&mut self, ids: Vec<u64>) {
        let ids: Vec<u64> = ids.into_iter().filter(|i| self.start.icons_asked.insert(*i)).collect();
        if ids.is_empty() {
            return;
        }
        let (client, ep) = self.start_client();
        self.start.spawn(client, ep, move |a, tx| {
            let Some(a) = a else { return };
            let Ok(urls) = a.icon_urls(&ids) else { return };
            for (id, url) in urls {
                let Ok(bytes) = a.image(&url) else { continue };
                let Ok(img) = image::load_from_memory(&bytes) else { continue };
                let img = img.thumbnail(150, 150).to_rgba8();
                let size = [img.width() as usize, img.height() as usize];
                let _ = tx.send(Msg::Icon(id, egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw())));
            }
        });
    }

    /// Studio's template list and the templates' icons: both public, so
    /// they load signed out too.
    fn start_templates(&mut self) {
        self.start.templates_asked = true;
        let ep = self.cloud.endpoints.clone();
        let known: Vec<u64> = self.start.templates.iter().map(|t| t.universe_id).collect();
        for u in &known {
            self.start.icons_asked.insert(*u);
        }
        self.start.spawn(None, ep.clone(), move |_, tx| {
            let list = templates::fetch_list(&ep.develop);
            let mut ids = known.clone();
            if let Ok(l) = &list {
                ids.extend(l.iter().map(|t| t.universe_id).filter(|u| !known.contains(u)));
            }
            let _ = tx.send(Msg::Templates(list));
            for (id, png) in templates::fetch_icons(&ep.thumbnails, &ids) {
                let Ok(img) = image::load_from_memory(&png) else { continue };
                let img = img.thumbnail(256, 256).to_rgba8();
                let size = [img.width() as usize, img.height() as usize];
                let _ = tx.send(Msg::Icon(id, egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw())));
            }
        });
    }

    /// Opens a template as Studio does: its place file (downloaded with the
    /// session, else cached), else the built-in copy. Decoding runs inside the
    /// worker thread so the UI thread never stalls on large `.rbxl` files.
    fn start_open_template(&mut self, t: TemplateInfo) {
        if self.start.opening.is_some() {
            return;
        }
        self.start.opening = Some(t.name.clone());
        let (client, ep) = self.start_client();
        self.start.spawn(client, ep, move |a, tx| {
            let (doc, how) = match templates::fetch_place(a.as_ref(), t.place_id) {
                Ok((bytes, src)) => match templates::new_place(&t, Some(&bytes)) {
                    Ok(d) => (Ok(d), match src {
                        Source::Downloaded(v) => format!("downloaded version {v}"),
                        Source::Cached(v) => format!("cached version {v}"),
                        Source::BuiltIn => "built in".into(),
                    }),
                    Err(e) => (templates::new_place(&t, None), format!("built in; its place file didn't load: {e}")),
                },
                Err(why) => (templates::new_place(&t, None), format!("built in; {why}")),
            };
            let _ = tx.send(Msg::TemplatePlace(t, doc, how));
        });
    }

    /// A fetched and decoded template becomes the document.
    fn start_finish_template(&mut self) {
        let Some((t, doc, how)) = self.start.opened.take() else { return };
        match doc {
            Ok(doc) => {
                // The editor camera starts at the template's saved Camera,
                // as Studio's does (set_document).
                self.set_document(doc);
                self.info(format!("New place from the {} template ({how})", t.name));
            }
            Err(e) => self.error(format!("Couldn't open the {} template: {e} ({how})", t.name)),
        }
    }

    fn start_open_custom(&mut self, c: Custom) {
        if self.start.opening.is_some() {
            return;
        }
        self.start.opening = Some(c.name.clone());
        let (client, ep) = self.start_client();
        self.start.spawn(client, ep, move |_, tx| {
            let r = std::fs::read(&c.file)
                .map_err(|e| format!("{}: {e}", c.file.display()))
                .and_then(|b| rustudio_core::doc::Document::from_place_bytes(&b, c.name.clone()));
            let _ = tx.send(Msg::CustomPlace(format!("c:{}", c.id), c.name, r));
        });
    }

    fn start_finish_custom(&mut self) {
        let Some((key, name, r)) = self.start.opened_custom.take() else { return };
        match r {
            Ok(doc) => {
                self.set_document(doc);
                self.start.tpl_capture = Some((key, self.game.doc.id, std::time::Instant::now()));
                self.info(format!("New place from your {name} template"));
            }
            Err(e) => self.start.tpl_note = Some((format!("Couldn't open {name}: {e}"), true)),
        }
    }

    /// Once a frame: a template opened a moment ago gets its preview, the 3D
    /// view as drawn once the place and its assets have loaded (through the
    /// place's saved camera, unless the person already moved it). One frame
    /// read back, nothing rendered for it.
    pub fn template_preview_tick(&mut self) {
        if let Some(rx) = &self.start.tpl_preview_rx {
            match rx.try_recv() {
                Ok((key, Ok(Some(path)))) => {
                    self.start.tpl.set_preview(&key, path);
                    self.start_save_templates();
                    self.start.tpl_preview_rx = None;
                }
                Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected) => self.start.tpl_preview_rx = None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let Some((key, doc, at)) = self.start.tpl_capture.clone() else { return };
        if self.game.doc.id != doc || at.elapsed().as_secs() > 120 {
            // Closed, or Play started, or it never settled.
            self.start.tpl_capture = None;
            return;
        }
        let settled = at.elapsed().as_secs_f32() >= 2.0
            && self.game.play.is_none()
            && self.game.viewport_rect.is_positive()
            && !self.place_loading()
            && self.game.draw_cache.waiting.is_empty()
            && rustudio_core::assets::content_queue_size() == 0
            && !self.game.assets.busy()
            && !self.game.textures.decoding();
        if !settled {
            return;
        }
        self.start.tpl_capture = None;
        let frame = self.game.renderer.as_ref().zip(self.game.render_state.as_ref()).and_then(|(r, rs)| r.read_frame(rs));
        let Some((w, h, rgba)) = frame else { return };
        let Some(id) = key.strip_prefix("c:").map(str::to_string) else { return };
        let (tx, rx) = channel();
        self.start.tpl_preview_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send((key, template_prefs::save_preview(&id, w, h, rgba)));
        });
    }

    /// A file dialog for the template editor closed with a file.
    pub fn start_template_file(&mut self, purpose: &crate::file_dialog::Purpose, path: PathBuf) {
        use crate::file_dialog::Purpose;
        let r = match purpose {
            Purpose::TemplateAdd => self.start.tpl.add(&path).map(|key| {
                // Where the new card shows: All, with its name ready to edit.
                if self.start.template_tab.is_some() {
                    self.start.template_tab = None;
                }
                let name = self.start.tpl.custom.last().map(|c| c.name.clone()).unwrap_or_default();
                self.start.tpl_rename = Some((key, name.clone()));
                format!("Added {name}: name it, or press Enter to keep that name")
            }),
            Purpose::TemplateThumb(key) => self.start.tpl.set_thumb(key, &path).map(|_| "Thumbnail set".to_string()),
            Purpose::TemplateReplace(key) => self.start.tpl.replace_file(key, &path).map(|_| format!("Now opens a copy of {}", path.display())),
            _ => return,
        };
        self.start.tpl_note = Some(match r {
            Ok(m) => (m, false),
            Err(e) => (e, true),
        });
        self.start_save_templates();
    }

    fn start_save_templates(&mut self) {
        if let Err(e) = self.start.tpl.save() {
            self.start.tpl_note = Some((format!("Couldn't save the template list: {e}"), true));
        }
    }

    fn start_template_dialog(&mut self, purpose: crate::file_dialog::Purpose) {
        use crate::file_dialog::{Kind as DKind, Purpose};
        let d = match purpose {
            Purpose::TemplateThumb(_) => crate::file_dialog::Request::new().add_filter("Image", &["png", "jpg", "jpeg"]),
            _ => crate::file_dialog::Request::new().add_filter("Roblox place", &["rbxl", "rbxlx"]),
        };
        let d = match self.ui.recent.iter().find(|p| p.is_file()).and_then(|p| p.parent()) {
            Some(dir) => d.set_directory(dir),
            None => d,
        };
        self.dialogs.start(purpose, d, DKind::PickFile);
    }

    /// Draws the Start Page over the whole window. False once it has gone
    /// (something was opened): the editor draws this frame instead.
    pub fn start_page_ui(&mut self, ui: &mut egui::Ui) -> bool {
        if !self.start.visible {
            return false;
        }
        if self.game.doc.id != self.start.doc_id {
            self.start.visible = false;
            return false;
        }
        let ctx = ui.ctx().clone();
        self.game.account.restore();
        let arrived = self.start.poll(&ctx);
        if !arrived.is_empty() {
            let _ = self.cloud.cache.sync_experience_names(&arrived);
        }
        if let Some(Ok(groups)) = &self.start.groups {
            // Only groups that list something (the others stay hidden).
            let shown = groups.iter().map(|g| g.id).filter(|id| {
                !matches!(self.start.lists.get(&ExperienceSource::Group(*id)).and_then(|p| p.list.as_ref()), None | Some(Err(_)))
                    && !matches!(self.start.lists.get(&ExperienceSource::Group(*id)).and_then(|p| p.list.as_ref()), Some(Ok(v)) if v.is_empty())
            });
            crate::group_icons::request(&ctx, &self.cloud.endpoints.thumbnails, shown);
        }
        if !self.start.templates_asked {
            self.start_templates();
        }
        if self.start.opened_custom.is_some() {
            self.start_finish_custom();
        }
        if self.start.opened.is_some() {
            self.start_finish_template();
            if self.game.doc.id != self.start.doc_id {
                self.start.visible = false;
                return false;
            }
        }
        // Signing in (or the session check finishing) fills the lists.
        let signed = self.game.account.signed_in();
        if signed && !self.start.loaded_signed_in {
            self.start.loaded_signed_in = true;
            self.start_load_all();
        }
        let mut todo: Vec<Do> = Vec::new();
        // Ctrl+N / Ctrl+O / Ctrl+Shift+O, as in Studio's start page.
        if !ctx.egui_wants_keyboard_input() {
            ctx.input_mut(|i| {
                use egui::{Key, KeyboardShortcut, Modifiers};
                if i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::N)) {
                    todo.push(Do::Template(self.start.default_template()));
                }
                if i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::O)) {
                    todo.push(Do::OpenFile(None));
                }
            });
        }

        let compact = ctx.content_rect().width() < 860.0;
        let nav_width = if compact { 196.0 } else { 224.0 };
        egui::Panel::top("start_top")
            .exact_size(52.0)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(theme::current().start_sidebar).inner_margin(egui::Margin::symmetric(16, 0)))
            .show(ui, |ui| {
                self.start_top(ui, &mut todo);
                let r = ui.max_rect();
                ui.painter().line_segment(
                    [Pos2::new(r.min.x - 16.0, r.max.y), Pos2::new(r.max.x + 16.0, r.max.y)],
                    Stroke::new(1.0, theme::current().border),
                );
            });
        egui::Panel::left("start_nav")
            .exact_size(nav_width)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().fill(theme::current().start_sidebar).inner_margin(egui::Margin { left: 12, right: 12, top: 14, bottom: 12 }))
            .show(ui, |ui| {
                self.start_nav(ui, &mut todo);
                let r = ui.max_rect();
                ui.painter().line_segment(
                    [Pos2::new(r.max.x + 12.0, r.min.y - 14.0), Pos2::new(r.max.x + 12.0, r.max.y + 12.0)],
                    Stroke::new(1.0, theme::current().border),
                );
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::current().start_canvas).inner_margin(egui::Margin::same(0)))
            .show(ui, |ui| self.start_body(ui, compact, &mut todo));

        for d in todo {
            match d {
                Do::Jump(k) => {
                    self.start.active_nav = k.clone();
                    self.start.collapsed.remove(&k);
                    self.start.jump = Some(k);
                }
                Do::Toggle(k) => {
                    if !self.start.collapsed.remove(&k) {
                        self.start.collapsed.insert(k);
                    }
                }
                Do::ShowAll(k) => {
                    if !self.start.expanded.remove(&k) {
                        self.start.expanded.insert(k);
                    }
                }
                Do::Refresh => self.start_load_all(),
                Do::More(src) => self.start_load_page(src),
                Do::Template(t) => self.start_open_template(t),
                Do::TemplateTab(k) => {
                    self.start.template_tab = k;
                    self.start.tpl_mine = false;
                }
                Do::TemplateMine => {
                    self.start.template_tab = None;
                    self.start.tpl_mine = true;
                }
                Do::TemplateCustom(c) => self.start_open_custom(c),
                Do::TemplateHide(k, hide) => {
                    self.start.tpl.set_hidden(&k, hide);
                    self.start_save_templates();
                }
                Do::TemplateMove(from, to, after) => {
                    let roblox = self.start.templates.clone();
                    self.start.tpl.move_entry(&roblox, &from, &to, after);
                    self.start_save_templates();
                }
                Do::TemplateAdd => self.start_template_dialog(crate::file_dialog::Purpose::TemplateAdd),
                Do::TemplateRename(k, name) => {
                    let name = name.trim().to_string();
                    if let (false, Some(c)) = (name.is_empty(), self.start.tpl.custom_mut(&k)) {
                        c.name = name;
                        self.start_save_templates();
                    }
                    self.start.tpl_rename = None;
                }
                Do::TemplateThumb(k) => self.start_template_dialog(crate::file_dialog::Purpose::TemplateThumb(k)),
                Do::TemplateReplace(k) => self.start_template_dialog(crate::file_dialog::Purpose::TemplateReplace(k)),
                Do::TemplateRemove(k) => {
                    if self.start.tpl_remove.as_deref() == Some(k.as_str()) {
                        let name = self.start.tpl.custom_mut(&k).map(|c| c.name.clone()).unwrap_or_default();
                        self.start.tpl.remove(&k);
                        self.start.tpl_remove = None;
                        self.start.tpl_note = Some((format!("Removed {name}"), false));
                        self.start_save_templates();
                    } else {
                        self.start.tpl_remove = Some(k);
                    }
                }
                Do::TemplateRestore => {
                    self.start.tpl.restore_defaults();
                    self.start.tpl_note = Some(("Roblox's templates are all back, in Roblox's order".into(), false));
                    self.start_save_templates();
                }
                Do::OpenFile(p) => self.request(PendingAction::Open(p)),
                Do::OpenFolder => self.request(PendingAction::OpenFolder),
                Do::Cloud(p, copy) => {
                    self.start.url_error = None;
                    self.open_cloud(p, None, copy);
                }
                Do::Forget(p) => {
                    let _ = self.cloud.cache.forget(p);
                }
                Do::ForgetFile(p) => {
                    self.ui.recent.retain(|r| *r != p);
                    crate::studio_ui::save_recent(&self.ui);
                }
                Do::Account => self.game.account.open = true,
                Do::Settings => self.ui.studio_settings.open_at("rustudio", false),
                Do::Copy(s) => ctx.copy_text(s),
            }
        }
        if self.start.busy() || self.cloud.busy() || self.game.account.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        true
    }

    fn start_top(&mut self, ui: &mut egui::Ui, todo: &mut Vec<Do>) {
        ui.horizontal_centered(|ui| {
            crate::icons::logo(ui, 26.0);
            ui.add_space(6.0);
            ui.label(RichText::new("rustudio").size(17.0).strong().color(theme::current().text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if self.game.account.signed_in() {
                    self.game
                        .account
                        .profile()
                        .map(|p| format!("@{}", p.name))
                        .unwrap_or_else(|| {
                            let raw = self.game.account.status_short();
                            let s = raw.trim_start_matches("Roblox: ").trim();
                            if s.starts_with('@') { s.to_string() } else { format!("@{s}") }
                        })
                } else {
                    "Sign in".to_string()
                };
                if top_pill_button(ui, None, &label, true)
                    .on_hover_text("Roblox account")
                    .clicked()
                {
                    todo.push(Do::Account);
                }
                ui.add_space(8.0);
                if top_pill_button(ui, Some("settings"), "Settings", true)
                    .on_hover_text("Studio Settings (Graphics API, Quality, UI Scale)")
                    .clicked()
                {
                    todo.push(Do::Settings);
                }
                ui.add_space(10.0);
                let search_w = (ui.available_width() - 12.0).clamp(115.0, 260.0);
                rounded_icon_input(
                    ui,
                    "start_search_input",
                    &mut self.start.search,
                    "search",
                    "Search",
                    search_w,
                    32.0,
                    true,
                );
            });
        });
    }

    fn start_nav(&mut self, ui: &mut egui::Ui, todo: &mut Vec<Do>) {
        ui.spacing_mut().item_spacing.y = 0.0;
        let w = ui.available_width();
        if sidebar_action_button(ui, w, 38.0, "plus", "New Experience", true)
            .on_hover_text(format!("A new Baseplate place ({})", crate::studio_ui::shortcut_label("Ctrl+N")))
            .clicked()
        {
            todo.push(Do::Template(self.start.default_template()));
        }
        ui.add_space(8.0);
        if sidebar_action_button(ui, w, 36.0, "file-text", "Open from File...", false)
            .on_hover_text(crate::studio_ui::shortcut_label("Ctrl+O"))
            .clicked()
        {
            todo.push(Do::OpenFile(None));
        }
        ui.add_space(6.0);
        if sidebar_action_button(ui, w, 36.0, "folder", "Open Folder...", false)
            .on_hover_text("A *.project.json folder (files are the truth)")
            .clicked()
        {
            todo.push(Do::OpenFolder);
        }
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.label(RichText::new("JUMP TO").size(10.5).strong().color(theme::current().text_dim));
        });
        ui.add_space(6.0);

        let mut entries: Vec<(String, String, Option<&'static str>, bool)> = vec![
            ("home".into(), "Home".into(), Some("home"), false),
            ("recent".into(), "Recent".into(), Some("clock"), false),
            ("files".into(), "Recent Files".into(), Some("file-code"), false),
            ("mine".into(), "My Experiences".into(), Some("stack-2"), false),
            ("shared".into(), "Shared with Me".into(), Some("users"), false),
        ];
        if let Some(Ok(groups)) = &self.start.groups {
            for g in groups {
                let has = self
                    .start
                    .lists
                    .get(&ExperienceSource::Group(g.id))
                    .map(|p| &p.list)
                    .is_none_or(|l| matches!(l, None | Some(Ok(_))) && !matches!(l, Some(Ok(v)) if v.is_empty()));
                // Not filtered by the group role's manageGroupGames: Roblox
                // also grants edit per experience (a role or member can
                // have canCloudEdit on one experience while the role flag
                // says false), and the Start Page search only returns
                // experiences this account can open. Empty lists stay hidden.
                if has {
                    entries.push((format!("group:{}", g.id), g.name.clone(), None, true));
                }
            }
        }
        let scroll_h = (ui.available_height() - 28.0).max(40.0);
        egui::ScrollArea::vertical()
            .id_salt("start_nav_scroll")
            .max_height(scroll_h)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                let mut groups_said = false;
                for (key, label, icon_name, indent) in entries {
                    if indent && !groups_said {
                        groups_said = true;
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.add_space(6.0);
                            ui.label(RichText::new("GROUPS").size(10.5).strong().color(theme::current().text_dim));
                        });
                        ui.add_space(4.0);
                    }
                    let active = self.start.active_nav == key;
                    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 34.0), Sense::click());
                    let bg = if active {
                        Some(theme::current().accent)
                    } else if resp.hovered() {
                        Some(theme::current().pill_bg)
                    } else {
                        None
                    };
                    if let Some(fill) = bg {
                        ui.painter().rect_filled(r, CornerRadius::same(8), fill);
                    }
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let mut x = r.min.x + 12.0;
                    let icon_color = if active {
                        theme::current().text_on_accent
                    } else if resp.hovered() {
                        theme::current().text
                    } else {
                        theme::current().text_muted
                    };
                    if let Some(id) = group_id(&key) {
                        let side = 18.0;
                        crate::group_icons::paint(
                            ui,
                            Rect::from_min_size(Pos2::new(x, r.center().y - side / 2.0), Vec2::splat(side)),
                            id,
                        );
                        x += side + 10.0;
                    } else if let Some(icon) = icon_name {
                        let ir = Rect::from_center_size(Pos2::new(x + 8.0, r.center().y), Vec2::splat(16.0));
                        rustudio_engine::ti::paint(ui.painter(), ir, icon, icon_color);
                        x += 26.0;
                    }
                    let font = egui::FontId::proportional(if indent { 13.0 } else { 13.5 });
                    let text_col = if active {
                        theme::current().text_on_accent
                    } else if resp.hovered() {
                        theme::current().text
                    } else {
                        theme::current().text_muted
                    };
                    let text = elide(ui.painter(), &label, &font, (r.max.x - x - 10.0).max(16.0));
                    ui.painter().text(
                        Pos2::new(x, r.center().y),
                        egui::Align2::LEFT_CENTER,
                        text,
                        font,
                        text_col,
                    );
                    if resp.clicked() {
                        todo.push(Do::Jump(key));
                    }
                }
            });
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("rustudio {}", env!("CARGO_PKG_VERSION")))
                        .size(11.5)
                        .color(theme::current().text_dim),
                );
            });
        });
    }

    fn start_body(&mut self, ui: &mut egui::Ui, compact: bool, todo: &mut Vec<Do>) {
        // Sticky bottom bar: Open by place ID or URL.
        egui::Panel::bottom("start_url")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::current().start_sidebar)
                    .inner_margin(egui::Margin::symmetric(if compact { 16 } else { 24 }, 10)),
            )
            .show(ui, |ui| {
                let r = ui.max_rect();
                let pad_x = if compact { 16.0 } else { 24.0 };
                ui.painter().line_segment(
                    [Pos2::new(r.min.x - pad_x, r.min.y - 10.0), Pos2::new(r.max.x + pad_x, r.min.y - 10.0)],
                    Stroke::new(1.0, theme::current().border),
                );
                self.start_url_row(ui, compact, todo);
            });

        let pad_x = if compact { 16 } else { 24 };
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::current().start_canvas)
                    .inner_margin(egui::Margin { left: pad_x, right: pad_x, top: 18, bottom: 0 }),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Home").size(24.0).strong().color(theme::current().text));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if top_pill_button(ui, Some("refresh"), "Refresh", !self.start.busy()).clicked() {
                            todo.push(Do::Refresh);
                        }
                        if self.start.busy() || self.cloud.busy() {
                            ui.add_space(6.0);
                            ui.spinner();
                            if self.cloud.busy() {
                                ui.label(RichText::new("Opening…").color(theme::current().text_muted));
                            }
                        }
                    });
                });
                if let Some(e) = self.cloud.open_error.clone().or(self.start.url_error.clone()) {
                    ui.add_space(8.0);
                    egui::Frame::new()
                        .fill(theme::current().warning.gamma_multiply(if theme::current().is_light { 0.14 } else { 0.22 }))
                        .stroke(Stroke::new(1.0, theme::current().warning.gamma_multiply(0.5)))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.label(RichText::new(e).size(12.5).color(theme::current().warning));
                        });
                }
                ui.add_space(12.0);
                egui::ScrollArea::vertical()
                    .id_salt("start_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let (top_anchor, _) = ui.allocate_exact_size(Vec2::new(1.0, 0.0), Sense::hover());
                        if self.start.jump.as_deref() == Some("home") {
                            self.start.jump = None;
                            ui.scroll_to_rect(top_anchor, Some(egui::Align::TOP));
                        }
                        self.start_home(ui, todo);
                    });
            });
    }

    fn start_url_row(&mut self, ui: &mut egui::Ui, compact: bool, todo: &mut Vec<Do>) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let prompt = if compact { "Place ID / URL:" } else { "Open by place ID or URL:" };
            ui.label(RichText::new(prompt).size(13.5).color(theme::current().text));
            let input_w = (ui.available_width() - 88.0).clamp(130.0, 340.0);
            let r = rounded_icon_input(
                ui,
                "start_url_input",
                &mut self.start.url,
                "link",
                "roblox.com/games/... or a place ID",
                input_w,
                34.0,
                false,
            );
            let enabled = !self.start.url.trim().is_empty();
            let open_clicked = accent_pill_button(ui, "Open", enabled, 68.0, 34.0).clicked();
            let enter = enabled && r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if open_clicked || enter {
                match parse_place_ref(&self.start.url) {
                    Ok(p) => todo.push(Do::Cloud(p.place_id, false)),
                    Err(e) => self.start.url_error = Some(e),
                }
            }
        });
    }

    /// A foldable section header (click to fold). Returns whether it's open.
    fn fold_header(&mut self, ui: &mut egui::Ui, key: &str, title: &str, count: Option<String>, todo: &mut Vec<Do>) -> bool {
        let open = !self.start.collapsed.contains(key);
        let w = ui.available_width();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 34.0), Sense::click());
        if self.start.jump.as_deref() == Some(key) {
            self.start.jump = None;
            ui.scroll_to_rect(r, Some(egui::Align::TOP));
        }
        let p = ui.painter();
        if resp.hovered() {
            p.rect_filled(r, CornerRadius::same(8), theme::current().pill_bg);
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let caret = if open { "caret-down-filled" } else { "caret-right-filled" };
        rustudio_engine::ti::paint(
            p,
            Rect::from_center_size(Pos2::new(r.min.x + 12.0, r.center().y), Vec2::splat(12.0)),
            caret,
            theme::current().text_muted,
        );
        let mut x = r.min.x + 26.0;
        if let Some(id) = group_id(key) {
            let side = 22.0;
            crate::group_icons::paint(ui, Rect::from_min_size(Pos2::new(x, r.center().y - side / 2.0), Vec2::splat(side)), id);
            x += side + 8.0;
        }
        let p = ui.painter();
        let font = egui::FontId::proportional(16.0);
        let tr = p.text(Pos2::new(x, r.center().y), egui::Align2::LEFT_CENTER, title, font, theme::current().text);
        let mut line_start = tr.max.x + 14.0;
        if let Some(n) = count {
            let cr = p.text(
                Pos2::new(tr.max.x + 8.0, r.center().y + 1.0),
                egui::Align2::LEFT_CENTER,
                n,
                egui::FontId::proportional(12.5),
                theme::current().text_muted,
            );
            line_start = cr.max.x + 14.0;
        }
        if line_start < r.max.x - 8.0 {
            p.line_segment(
                [Pos2::new(line_start, r.center().y), Pos2::new(r.max.x - 4.0, r.center().y)],
                Stroke::new(1.0, theme::current().border),
            );
        }
        if resp.clicked() {
            todo.push(Do::Toggle(key.to_string()));
        }
        ui.add_space(8.0);
        open
    }

    /// How many of a listing's experiences pass the search (None while loading / failed).
    fn listing_count(&self, src: ExperienceSource) -> Option<usize> {
        match self.start.lists.get(&src).and_then(|p| p.list.as_ref()) {
            Some(Ok(v)) if !v.is_empty() => Some(v.iter().filter(|e| self.matches(&e.name)).count()),
            _ => None,
        }
    }

    fn matches(&self, text: &str) -> bool {
        let q = self.start.search.trim().to_lowercase();
        q.is_empty() || text.to_lowercase().contains(&q)
    }

    fn start_home(&mut self, ui: &mut egui::Ui, todo: &mut Vec<Do>) {
        let searching = !self.start.search.trim().is_empty();
        self.start_templates_section(ui, searching, todo);

        // Recently opened from Roblox (the download cache's list).
        let recent: Vec<_> = self
            .cloud
            .cache
            .recent()
            .into_iter()
            .filter(|r| {
                self.matches(self.start.recent_display_name(&r.origin))
                    || self.matches(&r.origin.name)
                    || self.matches(&r.origin.experience)
            })
            .collect();
        if !(searching && recent.is_empty()) && self.fold_header(ui, "recent", "Recent", Some(recent.len().to_string()), todo) {
            if recent.is_empty() {
                ui.label(
                    RichText::new("Places you open from Roblox show up here.").color(theme::current().text_muted),
                );
            } else {
                let missing: Vec<u64> = recent
                    .iter()
                    .map(|r| r.origin.universe_id)
                    .filter(|u| !self.start.icons_asked.contains(u))
                    .collect();
                if !missing.is_empty() && self.game.account.signed_in() {
                    self.start_icons(missing);
                }
                let now = unix_now();
                let shown = self.capped(ui, "recent", recent.len());
                grid(ui, shown, |ui, i, card_w| {
                    let o = &recent[i].origin;
                    let display_name = self.start.recent_display_name(o);
                    let exp_title = self
                        .start
                        .fresh_experience_name(o.universe_id)
                        .unwrap_or(o.experience.as_str());
                    let sub = format!("Opened {}", ago(now, recent[i].opened_at));
                    let icon = self.start.icons.get(&o.universe_id).map(|t| t.id());
                    let r = card(ui, card_w, display_name, &sub, |p, rect| icon_thumb(p, rect, icon, display_name));
                    let r = r.on_hover_text(format!(
                        "{} by {}\nplace {} · universe {}",
                        exp_title,
                        o.creator_label(),
                        o.place_id,
                        o.universe_id
                    ));
                    if r.clicked() {
                        todo.push(Do::Cloud(o.place_id, false));
                    }
                    r.context_menu(|ui| {
                        if ui.button("Open").clicked() {
                            todo.push(Do::Cloud(o.place_id, false));
                            ui.close();
                        }
                        if ui.button("Open a local copy").clicked() {
                            todo.push(Do::Cloud(o.place_id, true));
                            ui.close();
                        }
                        if ui.button("Copy place ID").clicked() {
                            todo.push(Do::Copy(o.place_id.to_string()));
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("Remove from Recent").clicked() {
                            todo.push(Do::Forget(o.place_id));
                            ui.close();
                        }
                    });
                });
                self.show_all_button(ui, "recent", recent.len(), shown, todo);
            }
            ui.add_space(8.0);
        }

        let files = self.ui.recent.iter().filter(|p| self.matches(&p.display().to_string())).count();
        if !(searching && files == 0) && self.fold_header(ui, "files", "Recent Files", Some(files.to_string()), todo) {
            self.start_files(ui, usize::MAX, todo);
            ui.add_space(8.0);
        }

        // My Experiences, Shared with Me, then each group.
        let mut lists: Vec<(String, String, ExperienceSource, String)> = vec![
            ("mine".into(), "My Experiences".into(), ExperienceSource::Mine, "This account owns no experiences.".into()),
            ("shared".into(), "Shared with Me".into(), ExperienceSource::Shared, "No experiences are shared with this account.".into()),
        ];
        let groups = match self.start.groups.clone() {
            Some(Ok(g)) => g,
            _ => Vec::new(),
        };
        for g in &groups {
            let src = ExperienceSource::Group(g.id);
            let l = self.start.lists.get(&src).and_then(|p| p.list.as_ref());
            // Groups with nothing this account can open (or whose first
            // page hasn't come yet), or whose list failed, stay out of the
            // way (see the nav note on can_edit).
            if matches!(l, Some(Ok(v)) if v.is_empty()) {
                continue;
            }
            if matches!(l, Some(Err(_))) {
                continue;
            }
            lists.push((format!("group:{}", g.id), g.name.clone(), src, "This group has no experiences.".into()));
        }
        for (key, title, src, empty) in lists {
            let more = self.start.lists.get(&src).is_some_and(|p| p.more);
            let count = self.listing_count(src);
            // A search only sees the pages loaded so far, so a list with
            // more stays, with its Show more.
            if searching && count.unwrap_or(0) == 0 && !more {
                continue;
            }
            let count = count.map(|n| if more { format!("{n}+") } else { n.to_string() });
            if self.fold_header(ui, &key, &title, count, todo) {
                self.experience_grid(ui, &key, src, &empty, todo);
                ui.add_space(8.0);
            }
        }
        if let Some(Err(e)) = &self.start.groups {
            if self.game.account.signed_in() {
                ui.label(RichText::new(format!("Groups: {e}")).small().color(theme::current().warning));
            }
        }

        ui.add_space(24.0);
    }

    /// "Open a Template", as Studio's Home page has it: Roblox's templates
    /// in its order with their icons and names, the first HOME_MAX with
    /// "See All" for the rest, and the Templates page's tabs (All, Blank,
    /// Gameplay, Themed). Plus rustudio's Edit mode: hide templates, drag
    /// them into another order, and add the person's own from place files
    /// ("My Templates"; template_prefs.rs).
    fn start_templates_section(&mut self, ui: &mut egui::Ui, searching: bool, todo: &mut Vec<Do>) {
        let tab = self.start.template_tab;
        let mine = self.start.tpl_mine;
        let entries = self.start.tpl.entries(&self.start.templates);
        let hidden_n = entries.iter().filter(|e| self.start.tpl.is_hidden(e)).count();
        let has_custom = !self.start.tpl.custom.is_empty();
        let list: Vec<Entry> = entries
            .into_iter()
            .filter(|e| {
                let in_tab = match e {
                    Entry::Roblox(t) => !mine && tab.is_none_or(|k| t.kind == k),
                    Entry::Custom(_) => tab.is_none(),
                };
                in_tab && !self.start.tpl.is_hidden(e) && self.matches(e.name())
            })
            .collect();
        if searching && list.is_empty() {
            return;
        }
        self.start_template_drops(ui);

        // Title; on the right, Reset once something was hidden or moved.
        ui.horizontal(|ui| {
            ui.label(RichText::new("Open a Template").size(16.5).strong().color(theme::current().text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if (hidden_n > 0 || !self.start.tpl.order.is_empty())
                    && ui
                        .add(egui::Button::new(RichText::new("Reset").color(theme::current().text_muted)).frame(false))
                        .on_hover_text(format!("Bring back {} hidden template(s) and Roblox's order (your own templates stay)", hidden_n))
                        .clicked()
                {
                    todo.push(Do::TemplateRestore);
                }
            });
        });
        ui.add_space(3.0);
        if ui.ctx().input(|i| !i.raw.hovered_files.is_empty()) {
            egui::Frame::new()
                .fill(theme::current().accent_soft)
                .stroke(Stroke::new(1.0, theme::current().accent))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("Drop a .rbxl or .rbxlx file to add it as a template").color(theme::current().text));
                });
        } else {
            ui.label(
                RichText::new("See what's possible on Roblox in popular genres with our ready-made experiences, or start from scratch.")
                    .size(13.0)
                    .color(theme::current().text_muted),
            );
        }
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
            for (k, label) in [(None, "All"), (Some(Kind::Generic), Kind::Generic.label()), (Some(Kind::Gameplay), Kind::Gameplay.label()), (Some(Kind::Theme), Kind::Theme.label())] {
                if filter_pill(ui, label, !mine && tab == k).clicked() {
                    todo.push(Do::TemplateTab(k));
                }
            }
            if has_custom && filter_pill(ui, "My Templates", mine).clicked() {
                todo.push(Do::TemplateMine);
            }
            if let Some(name) = &self.start.opening {
                ui.add_space(10.0);
                ui.spinner();
                ui.label(RichText::new(format!("Opening {name}…")).color(theme::current().text_muted));
            }
        });
        if let Some((note, err)) = &self.start.tpl_note {
            ui.add_space(4.0);
            ui.label(RichText::new(note).color(if *err { theme::current().warning } else { theme::current().text_muted }));
        }
        ui.add_space(8.0);
        let all = self.start.expanded.contains("templates") || searching || tab.is_some() || mine;
        let shown = if all { list.len() } else { list.len().min(templates::HOME_MAX) };
        // The Add card ends the list (not in Blank / Gameplay / Themed, nor
        // while searching).
        let add = !searching && tab.is_none();
        if list.is_empty() && !add {
            ui.label(RichText::new("No Templates to display.").color(theme::current().text_muted));
            ui.add_space(14.0);
            return;
        }
        grid(ui, shown + usize::from(add), |ui, i, card_w| {
            if i == shown {
                if add_card(ui, card_w).on_hover_text("Add a place file (.rbxl / .rbxlx) as a template, or drop one on the page").clicked() {
                    todo.push(Do::TemplateAdd);
                }
                return;
            }
            self.template_card(ui, card_w, &list[i], todo);
        });
        if !searching && tab.is_none() && !mine && list.len() > templates::HOME_MAX {
            let label = if all { "Show less".to_string() } else { "See All".to_string() };
            if pill_button(ui, &label, true) {
                todo.push(Do::ShowAll("templates".into()));
            }
        }
        ui.add_space(14.0);
    }

    /// Place files dropped on the Start Page become templates.
    fn start_template_drops(&mut self, ui: &egui::Ui) {
        let dropped: Vec<PathBuf> = ui.ctx().input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        for p in dropped {
            self.start_template_file(&crate::file_dialog::Purpose::TemplateAdd, p);
        }
    }

    /// A custom template's thumbnail, loaded once.
    fn template_thumb(&mut self, ctx: &egui::Context, path: &PathBuf) -> Option<egui::TextureId> {
        self.start
            .tpl_thumbs
            .entry(path.clone())
            .or_insert_with(|| {
                let img = image::open(path).ok()?.to_rgba8();
                let size = [img.width() as usize, img.height() as usize];
                let ci = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
                Some(ctx.load_texture(format!("tpl_thumb_{}", path.display()), ci, egui::TextureOptions::LINEAR))
            })
            .as_ref()
            .map(|t| t.id())
    }

    /// One template card: click opens it, drag reorders; on hover the eye
    /// hides it (custom ones also get a ⋯ menu). The title is a text box
    /// while renaming.
    fn template_card(&mut self, ui: &mut egui::Ui, card_w: f32, e: &Entry, todo: &mut Vec<Do>) {
        let key = e.key();
        let allow_dnd = !cfg!(target_os = "android") || rustudio_engine::touch_input::kbm_active();
        let sense = if allow_dnd { Sense::click_and_drag() } else { Sense::click() };
        let (r, resp) = ui.allocate_exact_size(Vec2::new(card_w, CARD_H), sense);
        let thumb = match e {
            Entry::Roblox(t) => self.start.icons.get(&t.universe_id).map(|x| x.id()),
            Entry::Custom(c) => c.thumb.clone().or(c.preview.clone()).and_then(|p| self.template_thumb(ui.ctx(), &p)),
        };
        let sub = match e {
            Entry::Roblox(t) => t.kind.label().to_string(),
            Entry::Custom(c) => format!("My Template  ·  {}", c.source.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
        };
        let renaming = self.start.tpl_rename.as_ref().is_some_and(|(k, _)| *k == key);
        let dragging = allow_dnd && resp.dragged();
        // Over the card or its overlay buttons, nothing being carried.
        let carrying = egui::DragAndDrop::has_any_payload(ui.ctx());
        let hov = ui.rect_contains_pointer(r) && !dragging && !carrying;
        let title = if renaming { "" } else { e.name() };
        paint_card(ui, r, hov, title, &sub, |p, tr| match e {
            Entry::Roblox(t) => icon_thumb(p, tr, thumb, &t.name),
            Entry::Custom(c) => custom_thumb(p, tr, thumb, c.thumb.is_none() && c.preview.is_some(), &c.name),
        });
        let p = ui.painter().with_clip_rect(r.expand(GAP));
        let tr = Rect::from_min_size(r.min, Vec2::new(card_w, THUMB_H));
        if dragging {
            // The card's slot while it's carried, and the card at the pointer.
            p.rect_filled(r, CornerRadius::same(10), theme::current().start_canvas);
            dashed_rect(&p, r.shrink(1.0), theme::current().accent);
            if let Some(at) = ui.ctx().pointer_interact_pos() {
                let gp = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("tpl_ghost")));
                let g = Rect::from_min_size(at + Vec2::new(10.0, 10.0), Vec2::new(150.0, 34.0));
                gp.rect_filled(g, CornerRadius::same(6), theme::current().tab_active);
                gp.rect_stroke(g, CornerRadius::same(6), Stroke::new(1.5, theme::current().accent), egui::StrokeKind::Inside);
                let font = egui::FontId::proportional(13.0);
                let name = elide(&gp, e.name(), &font, 130.0);
                gp.text(g.left_center() + Vec2::new(10.0, 0.0), egui::Align2::LEFT_CENTER, name, font, theme::current().text);
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        }
        if allow_dnd {
            resp.dnd_set_drag_payload(TplDrag(key.clone()));
            if let Some(d) = resp.dnd_hover_payload::<TplDrag>().filter(|d| d.0 != key) {
                let after = ui.ctx().pointer_interact_pos().is_some_and(|q| q.x > r.center().x);
                let x = if after { r.max.x + GAP / 2.0 } else { r.min.x - GAP / 2.0 };
                ui.painter().with_clip_rect(r.expand(GAP)).line_segment(
                    [Pos2::new(x, r.min.y + 4.0), Pos2::new(x, r.max.y - 4.0)],
                    Stroke::new(3.0, theme::current().accent),
                );
                if let Some(d2) = resp.dnd_release_payload::<TplDrag>() {
                    todo.push(Do::TemplateMove(d2.0.clone(), key.clone(), after));
                }
                drop(d);
            }
        }
        // The overlay buttons (top right of the thumbnail).
        let mut bx = tr.max.x - 30.0;
        let mut menu_btn: Option<egui::Response> = None;
        if hov {
            let eye = Rect::from_min_size(Pos2::new(bx, tr.min.y + 6.0), Vec2::splat(24.0));
            let er = ui.interact(eye, ui.id().with(("tpl_eye", &key)), Sense::click());
            let pal = theme::current();
            round_button_bg(ui.painter(), eye, er.hovered());
            paint_eye(ui.painter(), eye.center(), !er.hovered(), if er.hovered() { pal.text_on_accent } else { pal.text });
            if er.on_hover_text("Hide this template (Reset brings it back)").clicked() {
                todo.push(Do::TemplateHide(key.clone(), true));
            }
            bx -= 28.0;
        }
        let more_id = ui.id().with(("tpl_more", &key));
        let menu_open = egui::Popup::is_id_open(ui.ctx(), more_id.with("popup"));
        if matches!(e, Entry::Custom(_)) && (hov || menu_open) {
            let dots = Rect::from_min_size(Pos2::new(bx, tr.min.y + 6.0), Vec2::splat(24.0));
            let mr = ui.interact(dots, more_id, Sense::click());
            let pal = theme::current();
            round_button_bg(ui.painter(), dots, mr.hovered());
            let dot_col = if mr.hovered() { pal.text_on_accent } else { pal.text };
            for dx in [-5.0, 0.0, 5.0] {
                ui.painter().circle_filled(dots.center() + Vec2::new(dx, 0.0), 1.7, dot_col);
            }
            menu_btn = Some(mr);
        }
        // Renaming: the title is a text box.
        if renaming {
            let tbox = Rect::from_min_size(Pos2::new(r.min.x + 8.0, tr.max.y + 6.0), Vec2::new(card_w - 16.0, 22.0));
            let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let (k, text) = self.start.tpl_rename.as_mut().unwrap();
            let k = k.clone();
            let te = ui.put(tbox, egui::TextEdit::singleline(text).font(egui::FontId::proportional(13.5)).margin(egui::Margin::symmetric(4, 2)));
            if !te.has_focus() && !te.lost_focus() && ui.memory(|m| m.focused().is_none()) {
                te.request_focus();
            }
            if te.lost_focus() {
                let name = if escape { e.name().to_string() } else { text.clone() };
                todo.push(Do::TemplateRename(k, name));
            }
        }
        if resp.clicked() {
            match e {
                Entry::Roblox(t) => todo.push(Do::Template(t.clone())),
                Entry::Custom(c) => todo.push(Do::TemplateCustom(c.clone())),
            }
        }
        let tip = match e {
            Entry::Roblox(t) => format!("{} template\nplace {} · universe {}", t.name, t.place_id, t.universe_id),
            Entry::Custom(c) => format!("{}\nfrom {}", c.name, c.source.display()),
        };
        let resp = if dragging || carrying { resp } else { resp.on_hover_text(tip) };
        let menu = |ui: &mut egui::Ui, todo: &mut Vec<Do>, start: &mut StartPage| {
            if ui.button("Open").clicked() {
                match e {
                    Entry::Roblox(t) => todo.push(Do::Template(t.clone())),
                    Entry::Custom(c) => todo.push(Do::TemplateCustom(c.clone())),
                }
                ui.close();
            }
            if let Entry::Custom(c) = e {
                if ui.button("Rename").clicked() {
                    start.tpl_rename = Some((key.clone(), c.name.clone()));
                    ui.close();
                }
                if ui.button("Set thumbnail…").clicked() {
                    todo.push(Do::TemplateThumb(key.clone()));
                    ui.close();
                }
                if ui.button("Replace place file…").clicked() {
                    todo.push(Do::TemplateReplace(key.clone()));
                    ui.close();
                }
                if ui.button("Copy original path").on_hover_text(c.source.display().to_string()).clicked() {
                    todo.push(Do::Copy(c.source.display().to_string()));
                    ui.close();
                }
            }
            if let Entry::Roblox(t) = e {
                if ui.button("Copy place ID").clicked() {
                    todo.push(Do::Copy(t.place_id.to_string()));
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("Hide").clicked() {
                todo.push(Do::TemplateHide(key.clone(), true));
                ui.close();
            }
            if matches!(e, Entry::Custom(_)) {
                let armed = start.tpl_remove.as_deref() == Some(key.as_str());
                let label = RichText::new(if armed { "Click again to remove" } else { "Remove…" }).color(theme::current().danger);
                if ui.button(label).clicked() {
                    todo.push(Do::TemplateRemove(key.clone()));
                    if armed {
                        ui.close();
                    }
                }
            }
        };
        if let Some(mr) = &menu_btn {
            egui::Popup::menu(mr).show(|ui| menu(ui, todo, &mut self.start));
        }
        resp.context_menu(|ui| menu(ui, todo, &mut self.start));
    }

    fn start_files(&mut self, ui: &mut egui::Ui, max: usize, todo: &mut Vec<Do>) {
        let files: Vec<PathBuf> = self
            .ui
            .recent
            .iter()
            .filter(|p| self.matches(&p.display().to_string()))
            // Home lists what still exists; Recent Files shows everything.
            .filter(|p| max == usize::MAX || p.exists())
            .take(max)
            .cloned()
            .collect();
        if files.is_empty() {
            ui.label(RichText::new("Files and folders you open show up here.").color(theme::current().text_muted));
            return;
        }
        let w = ui.available_width().min(900.0);
        for p in files {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.display().to_string());
            let exists = p.exists();
            let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 46.0), Sense::click());
            let fill = if resp.hovered() { theme::current().start_card_hover } else { theme::current().start_card };
            let stroke_col = if resp.hovered() { theme::current().accent } else { theme::current().border };
            ui.painter().rect_filled(r, CornerRadius::same(8), fill);
            ui.painter().rect_stroke(r, CornerRadius::same(8), Stroke::new(1.0, stroke_col), egui::StrokeKind::Inside);
            if resp.hovered() && exists {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let kind = if p.is_dir() {
                "Folder"
            } else {
                p.extension().and_then(|e| e.to_str()).unwrap_or("")
            };
            let badge = Rect::from_min_size(r.min + Vec2::new(10.0, 9.0), Vec2::new(32.0, 28.0));
            ui.painter().rect_filled(badge, CornerRadius::same(6), theme::current().pill_bg);
            let tag = if p.is_dir() { "DIR".to_string() } else { kind.to_uppercase().chars().take(5).collect() };
            ui.painter().text(
                badge.center(),
                egui::Align2::CENTER_CENTER,
                tag,
                egui::FontId::proportional(9.0),
                theme::current().text,
            );
            let max_text_w = (r.max.x - (badge.max.x + 12.0) - 12.0).max(40.0);
            let name_font = egui::FontId::proportional(13.5);
            let name_elided = elide(ui.painter(), &name, &name_font, max_text_w);
            ui.painter().text(
                Pos2::new(badge.max.x + 12.0, r.min.y + 15.0),
                egui::Align2::LEFT_CENTER,
                name_elided,
                name_font,
                if exists { theme::current().text } else { theme::current().text_muted },
            );
            let sub = if exists {
                format!("{}  ·  {}", kind, p.parent().map(|d| d.display().to_string()).unwrap_or_default())
            } else {
                format!("missing  ·  {}", p.display())
            };
            let sub_font = egui::FontId::proportional(11.5);
            let sub_elided = elide(ui.painter(), &sub, &sub_font, max_text_w);
            ui.painter().text(
                Pos2::new(badge.max.x + 12.0, r.min.y + 32.0),
                egui::Align2::LEFT_CENTER,
                sub_elided,
                sub_font,
                theme::current().text_muted,
            );
            ui.add_space(4.0);
            if resp.clicked() && exists {
                if p.is_dir() {
                    self.open_folder(p.clone(), true);
                } else {
                    todo.push(Do::OpenFile(Some(p.clone())));
                }
            }
            resp.context_menu(|ui| {
                if ui.add_enabled(exists, egui::Button::new("Open")).clicked() {
                    todo.push(Do::OpenFile(Some(p.clone())));
                    ui.close();
                }
                if ui.button("Copy path").clicked() {
                    todo.push(Do::Copy(p.display().to_string()));
                    ui.close();
                }
                ui.separator();
                if ui.button("Remove from Recent").clicked() {
                    todo.push(Do::ForgetFile(p.clone()));
                    ui.close();
                }
            });
        }
    }

    fn start_signed_out_or_loading(&self, ui: &mut egui::Ui, todo: &mut Vec<Do>) {
        if self.game.account.signed_in() {
            ui.label(RichText::new("Loading…").color(theme::current().text_muted));
        } else {
            ui.label(RichText::new(signed_out()).color(theme::current().text_muted));
            if ui.button("Sign in…").clicked() {
                todo.push(Do::Account);
            }
        }
    }

    /// How many cards a section shows: two rows, unless opened with
    /// "Show all" or a search is narrowing it.
    fn capped(&self, ui: &egui::Ui, key: &str, n: usize) -> usize {
        if self.start.expanded.contains(key) || !self.start.search.trim().is_empty() {
            return n;
        }
        n.min(per_row(ui) * 2)
    }

    /// "Show all (N)" under a capped section, "Show less" once opened.
    fn show_all_button(&self, ui: &mut egui::Ui, key: &str, n: usize, shown: usize, todo: &mut Vec<Do>) {
        let open = self.start.expanded.contains(key);
        if shown >= n && !open {
            return;
        }
        if open && n <= per_row(ui) * 2 {
            return;
        }
        let label = if open { "Show less".to_string() } else { format!("Show {} more", n - shown) };
        if pill_button(ui, &label, true) {
            todo.push(Do::ShowAll(key.to_string()));
        }
        ui.add_space(10.0);
    }

    /// Under an experience section: "Show N more" opens it past its first
    /// two rows; once everything loaded is shown, "Show more" asks Roblox for
    /// the next page (a click, not scrolling, so passing a long section on
    /// the way to the next one doesn't keep loading it).
    fn experience_buttons(&self, ui: &mut egui::Ui, key: &str, src: ExperienceSource, n: usize, shown: usize, todo: &mut Vec<Do>) {
        let (more, loading) = self.start.lists.get(&src).map_or((false, false), |p| (p.more, p.loading));
        let open = self.start.expanded.contains(key);
        let less = open && (n > per_row(ui) * 2 || more);
        if shown >= n && !more && !less {
            return;
        }
        ui.horizontal(|ui| {
            if shown < n {
                if pill_button(ui, &format!("Show {} more", n - shown), true) {
                    todo.push(Do::ShowAll(key.to_string()));
                }
            } else if more {
                let label = if loading { "Loading…" } else { "Show more" };
                if pill_button(ui, label, !loading) {
                    todo.push(Do::More(src));
                }
            }
            if less && pill_button(ui, "Show less", true) {
                todo.push(Do::ShowAll(key.to_string()));
            }
        });
        ui.add_space(10.0);
    }

    fn experience_grid(&mut self, ui: &mut egui::Ui, key: &str, src: ExperienceSource, empty: &str, todo: &mut Vec<Do>) {
        let list: Listing = self.start.lists.get(&src).and_then(|p| p.list.clone());
        let exps = match &list {
            None => {
                self.start_signed_out_or_loading(ui, todo);
                return;
            }
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(theme::current().warning));
                if !self.game.account.signed_in() && ui.button("Sign in…").clicked() {
                    todo.push(Do::Account);
                }
                return;
            }
            Some(Ok(v)) => v,
        };
        if exps.is_empty() {
            let msg = if self.start.busy() { "Loading…" } else { empty };
            ui.label(RichText::new(msg).color(theme::current().text_muted));
            return;
        }
        let exps: Vec<&Experience> = exps.iter().filter(|e| self.matches(&e.name)).collect();
        let missing: Vec<u64> = exps.iter().map(|e| e.id).filter(|u| !self.start.icons_asked.contains(u)).collect();
        let shown = self.capped(ui, key, exps.len());
        let missing: Vec<u64> = missing.into_iter().filter(|u| exps[..shown].iter().any(|e| e.id == *u)).collect();
        if !missing.is_empty() {
            self.start_icons(missing);
        }
        grid(ui, shown, |ui, i, card_w| {
            let e = exps[i];
            let sub = if e.updated.is_empty() {
                creator(e)
            } else {
                format!("Updated {}", e.updated.get(..10).unwrap_or(&e.updated))
            };
            let icon = self.start.icons.get(&e.id).map(|t| t.id());
            let r = card(ui, card_w, &e.name, &sub, |p, rect| {
                icon_thumb(p, rect, icon, &e.name);
                if e.team_create == Some(true) {
                    let b = Rect::from_min_size(rect.min + Vec2::new(6.0, 6.0), Vec2::new(86.0, 18.0));
                    p.rect_filled(b, CornerRadius::same(3), Color32::from_black_alpha(180));
                    p.text(b.center(), egui::Align2::CENTER_CENTER, "Team Create", egui::FontId::proportional(11.0), Color32::WHITE);
                }
            });
            let r = r.on_hover_text(format!("{}\nby {} · universe {}", e.name, creator(e), e.id));
            if r.clicked() {
                if let Some(p) = e.root_place_id {
                    todo.push(Do::Cloud(p, false));
                }
            }
            r.context_menu(|ui| {
                if let Some(p) = e.root_place_id {
                    if ui.button("Open").clicked() {
                        todo.push(Do::Cloud(p, false));
                        ui.close();
                    }
                    if ui.button("Open a local copy").clicked() {
                        todo.push(Do::Cloud(p, true));
                        ui.close();
                    }
                    if ui.button("Copy start place ID").clicked() {
                        todo.push(Do::Copy(p.to_string()));
                        ui.close();
                    }
                }
                if ui.button("Copy universe ID").clicked() {
                    todo.push(Do::Copy(e.id.to_string()));
                    ui.close();
                }
            });
        });
        self.experience_buttons(ui, key, src, exps.len(), shown, todo);
    }
}

fn creator(e: &Experience) -> String {
    format!("{}{}", if e.creator_type == CreatorKind::User { "@" } else { "" }, e.creator_name)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn ago(now: u64, then: u64) -> String {
    let s = now.saturating_sub(then);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// Lays `n` cards out in rows that fill the width.
/// Cards per row at the current width.
fn top_pill_button(ui: &mut egui::Ui, icon: Option<&str>, label: &str, enabled: bool) -> egui::Response {
    let font = egui::FontId::proportional(13.0);
    let text_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), theme::current().text).size().x;
    let icon_w = if icon.is_some() { 20.0 } else { 0.0 };
    let w = (text_w + icon_w + 24.0).max(58.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 32.0), sense);
    let hov = enabled && resp.hovered();
    let fill = if hov { theme::current().pill_hover } else { theme::current().pill_bg };
    let border = if hov { theme::current().border_strong } else { theme::current().border };
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(8), fill);
    p.rect_stroke(r, CornerRadius::same(8), Stroke::new(1.0, border), egui::StrokeKind::Inside);
    let text_col = if enabled { theme::current().text } else { theme::current().text_dim };
    let total_w = text_w + icon_w;
    let mut x = r.center().x - total_w * 0.5;
    if let Some(name) = icon {
        let ir = Rect::from_center_size(Pos2::new(x + 7.5, r.center().y), Vec2::splat(15.0));
        rustudio_engine::ti::paint(p, ir, name, if enabled { theme::current().text_muted } else { theme::current().text_dim });
        x += icon_w;
    }
    p.text(Pos2::new(x, r.center().y), egui::Align2::LEFT_CENTER, label, font, text_col);
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn sidebar_action_button(
    ui: &mut egui::Ui,
    w: f32,
    h: f32,
    icon: &str,
    label: &str,
    primary: bool,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let hov = resp.hovered();
    let p = ui.painter();
    if primary {
        p.rect_filled(r, CornerRadius::same(8), if hov { theme::current().accent_hover } else { theme::current().accent });
    } else {
        p.rect_filled(r, CornerRadius::same(8), if hov { theme::current().pill_hover } else { theme::current().pill_bg });
        p.rect_stroke(
            r,
            CornerRadius::same(8),
            Stroke::new(1.0, if hov { theme::current().border_strong } else { theme::current().border }),
            egui::StrokeKind::Inside,
        );
    }
    let font = egui::FontId::proportional(13.5);
    let text_col = if primary { theme::current().text_on_accent } else { theme::current().text };
    let icon_col = if primary { theme::current().text_on_accent } else { theme::current().text_muted };
    let text_w = p.layout_no_wrap(label.to_string(), font.clone(), text_col).size().x;
    let total_w = 22.0 + text_w;
    let start_x = (r.center().x - total_w * 0.5).max(r.min.x + 10.0);
    let ir = Rect::from_center_size(Pos2::new(start_x + 7.5, r.center().y), Vec2::splat(15.0));
    rustudio_engine::ti::paint(p, ir, icon, icon_col);
    let elided = elide(p, label, &font, (r.max.x - (start_x + 22.0) - 8.0).max(20.0));
    p.text(Pos2::new(start_x + 22.0, r.center().y), egui::Align2::LEFT_CENTER, elided, font, text_col);
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn accent_pill_button(ui: &mut egui::Ui, label: &str, enabled: bool, min_w: f32, h: f32) -> egui::Response {
    let font = egui::FontId::proportional(13.5);
    let text_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), theme::current().text_on_accent).size().x;
    let w = (text_w + 28.0).max(min_w);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, h), sense);
    let hov = enabled && resp.hovered();
    let p = ui.painter();
    let fill = if !enabled {
        theme::current().pill_bg
    } else if hov {
        theme::current().accent_hover
    } else {
        theme::current().accent
    };
    p.rect_filled(r, CornerRadius::same(8), fill);
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        label,
        font,
        if enabled { theme::current().text_on_accent } else { theme::current().text_dim },
    );
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn filter_pill(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let font = egui::FontId::proportional(13.0);
    let text_w = ui.painter().layout_no_wrap(label.to_string(), font.clone(), theme::current().text_on_accent).size().x;
    let (r, resp) = ui.allocate_exact_size(Vec2::new(text_w + 26.0, 30.0), Sense::click());
    let p = ui.painter();
    if active {
        p.rect_filled(r, CornerRadius::same(8), theme::current().accent);
    } else if resp.hovered() {
        p.rect_filled(r, CornerRadius::same(8), theme::current().pill_bg);
    }
    p.text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        label,
        font,
        if active { theme::current().text_on_accent } else if resp.hovered() { theme::current().text } else { theme::current().text_muted },
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

fn rounded_icon_input(
    ui: &mut egui::Ui,
    id_salt: &str,
    value: &mut String,
    icon: &str,
    hint: &str,
    width: f32,
    height: f32,
    clearable: bool,
) -> egui::Response {
    let (r, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let edit_id = ui.id().with(id_salt);
    let focused = ui.memory(|m| m.has_focus(edit_id));
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(8), theme::current().input_bg);
    p.rect_stroke(
        r,
        CornerRadius::same(8),
        Stroke::new(1.0, if focused { theme::current().accent } else { theme::current().border }),
        egui::StrokeKind::Inside,
    );
    let ir = Rect::from_center_size(Pos2::new(r.min.x + 16.0, r.center().y), Vec2::splat(15.0));
    rustudio_engine::ti::paint(p, ir, icon, if focused { theme::current().text_muted } else { theme::current().text_muted });

    let right_pad = if clearable && !value.is_empty() { 28.0 } else { 10.0 };
    let text_rect = Rect::from_min_max(
        Pos2::new(r.min.x + 30.0, r.min.y + 4.0),
        Pos2::new((r.max.x - right_pad).max(r.min.x + 40.0), r.max.y - 4.0),
    );
    let resp = ui.put(
        text_rect,
        egui::TextEdit::singleline(value)
            .id(edit_id)
            .frame(egui::Frame::NONE)
            .font(egui::FontId::proportional(13.0))
            .text_color(theme::current().text)
            .hint_text(RichText::new(hint).color(theme::current().text_dim))
            .vertical_align(egui::Align::Center),
    );
    if clearable && !value.is_empty() {
        let xr = Rect::from_center_size(Pos2::new(r.max.x - 14.0, r.center().y), Vec2::splat(18.0));
        let xresp = ui.interact(xr, edit_id.with("clear"), Sense::click());
        rustudio_engine::ti::paint(
            ui.painter(),
            xr.shrink(3.0),
            "x",
            if xresp.hovered() { theme::current().text } else { theme::current().text_muted },
        );
        if xresp.clicked() {
            value.clear();
        }
    }
    resp
}

fn pill_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> bool {
    let b = egui::Button::new(RichText::new(label).size(13.0).color(theme::current().text))
        .fill(theme::current().pill_bg)
        .stroke(Stroke::new(1.0, theme::current().border))
        .corner_radius(CornerRadius::same(8));
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = Vec2::new(14.0, 6.0);
        ui.add_enabled(enabled, b).clicked()
    })
    .inner
}

fn per_row(ui: &egui::Ui) -> usize {
    (((ui.available_width() + GAP) / (MIN_CARD_W + GAP)).floor() as usize).max(1)
}

fn grid(ui: &mut egui::Ui, n: usize, mut each: impl FnMut(&mut egui::Ui, usize, f32)) {
    let cols = per_row(ui);
    let avail = ui.available_width().max(MIN_CARD_W);
    let card_w = (((avail + GAP) / cols as f32) - GAP).floor().clamp(MIN_CARD_W, MAX_CARD_W);
    let mut i = 0;
    while i < n {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for _ in 0..cols {
                if i >= n {
                    break;
                }
                each(ui, i, card_w);
                i += 1;
            }
        });
        ui.add_space(GAP);
    }
}

/// A card: thumbnail (drawn by `thumb`), title and one dim line.
fn card(ui: &mut egui::Ui, card_w: f32, title: &str, sub: &str, thumb: impl FnOnce(&egui::Painter, Rect)) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(card_w, CARD_H), Sense::click());
    paint_card(ui, r, resp.hovered(), title, sub, thumb);
    resp
}

fn paint_card(ui: &egui::Ui, r: Rect, hov: bool, title: &str, sub: &str, thumb: impl FnOnce(&egui::Painter, Rect)) {
    let p = ui.painter().with_clip_rect(r);
    let card_w = r.width();
    p.rect_filled(r, CornerRadius::same(10), if hov { theme::current().start_card_hover } else { theme::current().start_card });
    let tr = Rect::from_min_size(r.min, Vec2::new(card_w, THUMB_H));
    thumb(&p.with_clip_rect(tr), tr);
    p.rect_stroke(
        r,
        CornerRadius::same(10),
        Stroke::new(if hov { 1.5 } else { 1.0 }, if hov { theme::current().accent } else { theme::current().border }),
        egui::StrokeKind::Inside,
    );
    let font = egui::FontId::proportional(13.5);
    let title = elide(&p, title, &font, (card_w - 22.0).max(20.0));
    p.text(Pos2::new(r.min.x + 12.0, tr.max.y + 18.0), egui::Align2::LEFT_CENTER, title, font, theme::current().text);
    let small = egui::FontId::proportional(11.5);
    let sub = elide(&p, sub, &small, (card_w - 22.0).max(20.0));
    p.text(Pos2::new(r.min.x + 12.0, tr.max.y + 37.0), egui::Align2::LEFT_CENTER, sub, small, theme::current().text_muted);
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// What a template card carries while it's dragged: its key.
struct TplDrag(String);

/// The dashed "Add template" card at the end of the list in Edit mode.
fn add_card(ui: &mut egui::Ui, card_w: f32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(card_w, CARD_H), Sense::click());
    let p = ui.painter().with_clip_rect(r.expand(2.0));
    let hov = resp.hovered();
    p.rect_filled(r, CornerRadius::same(10), if hov { theme::current().start_card_hover } else { theme::current().start_card.gamma_multiply(0.7) });
    if hov {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    dashed_rect(&p, r.shrink(1.0), if hov { theme::current().accent } else { theme::current().border });
    let c = Pos2::new(r.center().x, r.min.y + THUMB_H / 2.0 + 4.0);
    p.circle_filled(c, 22.0, if hov { theme::current().accent } else { theme::current().pill_bg });
    let col = if hov { theme::current().text_on_accent } else { theme::current().text };
    p.line_segment([c - Vec2::new(8.0, 0.0), c + Vec2::new(8.0, 0.0)], Stroke::new(2.0, col));
    p.line_segment([c - Vec2::new(0.0, 8.0), c + Vec2::new(0.0, 8.0)], Stroke::new(2.0, col));
    let tr = Rect::from_min_size(r.min, Vec2::new(card_w, THUMB_H));
    p.text(Pos2::new(r.min.x + 12.0, tr.max.y + 18.0), egui::Align2::LEFT_CENTER, "Add template", egui::FontId::proportional(13.5), theme::current().text);
    p.text(
        Pos2::new(r.min.x + 12.0, tr.max.y + 37.0),
        egui::Align2::LEFT_CENTER,
        "From a place file…",
        egui::FontId::proportional(11.5),
        theme::current().text_muted,
    );
    resp
}

fn dashed_rect(p: &egui::Painter, r: Rect, col: Color32) {
    let s = Stroke::new(1.5, col);
    let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    for w in corners.windows(2) {
        p.extend(egui::Shape::dashed_line(&[w[0], w[1]], s, 6.0, 4.0));
    }
}

/// Theme-aware round backing of a button drawn over a thumbnail.
fn round_button_bg(p: &egui::Painter, r: Rect, hov: bool) {
    let pal = theme::current();
    let radius = r.width() / 2.0;
    if hov {
        p.circle_filled(r.center(), radius, pal.accent);
    } else {
        p.circle_filled(r.center(), radius, pal.popup_bg.gamma_multiply(0.92));
        p.circle_stroke(r.center(), radius, Stroke::new(1.0, pal.border));
    }
}

/// An eye (open), or one struck through (hidden).
fn paint_eye(p: &egui::Painter, c: Pos2, open: bool, col: Color32) {
    let n = 12;
    let lid = |sign: f32| -> Vec<Pos2> {
        (0..=n)
            .map(|i| {
                let t = i as f32 / n as f32 * 2.0 - 1.0;
                c + Vec2::new(t * 7.0, sign * 4.2 * (1.0 - t * t))
            })
            .collect()
    };
    let s = Stroke::new(1.4, col);
    p.add(egui::Shape::line(lid(-1.0), s));
    p.add(egui::Shape::line(lid(1.0), s));
    p.circle_filled(c, 2.1, col);
    if !open {
        p.line_segment([c + Vec2::new(-6.5, -6.0), c + Vec2::new(6.5, 6.0)], Stroke::new(1.6, col));
    }
}

/// One of the person's templates: the picture they set (a square, like
/// Roblox's icons), else its preview (the whole thumbnail: the 3D view the
/// last time it was opened), else a tile with its initials in a colour
/// from its name.
fn custom_thumb(p: &egui::Painter, r: Rect, tex: Option<egui::TextureId>, full: bool, name: &str) {
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    if let (Some(t), true) = (tex, full) {
        p.add(egui::epaint::RectShape::filled(r, CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, Color32::WHITE).with_texture(t, uv));
        return;
    }
    p.rect_filled(r, CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, theme::current().panel_alt);
    let side = (r.height() - 18.0).min(r.width() - 20.0).max(40.0);
    let ir = Rect::from_center_size(r.center(), Vec2::splat(side));
    if let Some(t) = tex {
        p.add(egui::epaint::RectShape::filled(ir, CornerRadius::same(8), Color32::WHITE).with_texture(t, uv));
        return;
    }
    let h = name.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    let hue = (h % 360) as f32 / 360.0;
    let base: Color32 = egui::ecolor::Hsva::new(hue, 0.55, 0.62, 1.0).into();
    p.rect_filled(ir, CornerRadius::same(8), base);
    // A lighter top half reads as a soft gradient.
    let top = Rect::from_min_max(ir.min, Pos2::new(ir.max.x, ir.center().y));
    p.rect_filled(top, CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 }, Color32::from_white_alpha(22));
    let initials: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .flat_map(|c| c.to_uppercase())
        .collect();
    p.text(ir.center(), egui::Align2::CENTER_CENTER, initials, egui::FontId::proportional(32.0), Color32::WHITE);
}

fn elide(p: &egui::Painter, s: &str, font: &egui::FontId, max: f32) -> String {
    let width = |t: &str| p.layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x;
    if width(s) <= max {
        return s.to_string();
    }
    let mut out: String = s.to_string();
    while !out.is_empty() && width(&format!("{out}…")) > max {
        out.pop();
    }
    format!("{out}…")
}

/// The group of a "group:<id>" list key.
fn group_id(key: &str) -> Option<u64> {
    key.strip_prefix("group:")?.parse().ok()
}

/// The experience's icon, centred on a blurred-looking fill; a letter tile
/// until it loads.
fn icon_thumb(p: &egui::Painter, r: Rect, icon: Option<egui::TextureId>, name: &str) {
    p.rect_filled(r, CornerRadius { nw: 10, ne: 10, sw: 0, se: 0 }, theme::current().panel_alt);
    let side = (r.height() - 18.0).min(r.width() - 20.0).max(40.0);
    let ir = Rect::from_center_size(r.center(), Vec2::splat(side));
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    match icon {
        Some(t) => {
            p.add(egui::epaint::RectShape::filled(ir, CornerRadius::same(8), Color32::WHITE).with_texture(t, uv));
        }
        None => {
            let h = name.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
            let c = Color32::from_rgb(60 + (h % 90) as u8, 70 + ((h >> 8) % 80) as u8, 110 + ((h >> 16) % 100) as u8);
            p.rect_filled(ir, CornerRadius::same(8), c);
            let letter: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
            p.text(ir.center(), egui::Align2::CENTER_CENTER, letter, egui::FontId::proportional(34.0), Color32::WHITE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::templates::{self, TemplateInfo};
    use rustudio_core::doc::Document;

    fn info(place_id: u64) -> TemplateInfo {
        templates::measured().into_iter().find(|t| t.place_id == place_id).unwrap()
    }

    fn builtin(place_id: u64) -> Document {
        templates::new_place(&info(place_id), None).unwrap()
    }

    fn exp(id: u64) -> Experience {
        Experience {
            id,
            name: format!("e{id}"),
            root_place_id: Some(id + 1),
            creator_type: CreatorKind::Group,
            creator_id: 9,
            creator_name: "g".into(),
            updated: String::new(),
            team_create: None,
        }
    }

    fn group(id: u64) -> GroupInfo {
        GroupInfo { id, name: format!("g{id}"), role: "r".into(), can_edit: None }
    }

    fn rows(sp: &StartPage, g: u64) -> Option<Vec<u64>> {
        match &sp.lists.get(&ExperienceSource::Group(g))?.list {
            Some(Ok(v)) => Some(v.iter().map(|e| e.id).collect()),
            _ => None,
        }
    }

    /// The groups come first, then each group's page as it arrives; a
    /// cached list shows until its page replaces it; replies from an older
    /// load are dropped.
    #[test]
    fn group_lists_fill_as_pages_arrive() {
        let mut sp = StartPage { gen: 2, ..Default::default() };
        // Group 1 from the disk cache.
        sp.lists.insert(
            ExperienceSource::Group(1),
            Paged { list: Some(Ok(vec![exp(10)])), page: 0, more: false, loading: true, refreshing: true },
        );
        sp.groups = Some(Ok(vec![group(1)]));
        sp.groups_arrived(Ok(vec![group(1), group(2), group(3)]));
        assert_eq!(rows(&sp, 1), Some(vec![10]));
        assert_eq!(rows(&sp, 2), Some(vec![]));
        assert!(sp.lists[&ExperienceSource::Group(2)].loading);
        let ctx = egui::Context::default();
        sp.tx.send(Msg::Page(1, ExperienceSource::Group(2), 0, Ok((vec![exp(99)], false)))).unwrap();
        sp.tx.send(Msg::Page(2, ExperienceSource::Group(2), 0, Ok((vec![exp(20)], true)))).unwrap();
        sp.tx.send(Msg::Page(2, ExperienceSource::Group(1), 0, Ok((vec![exp(11), exp(12)], false)))).unwrap();
        sp.poll(&ctx);
        assert_eq!(rows(&sp, 1), Some(vec![11, 12]));
        assert_eq!(rows(&sp, 2), Some(vec![20]));
        let p = &sp.lists[&ExperienceSource::Group(2)];
        assert!(!p.loading && p.more && p.page == 1);
        // A group the account left goes; a failed refresh keeps the cache.
        sp.lists.get_mut(&ExperienceSource::Group(1)).unwrap().refreshing = true;
        sp.lists.get_mut(&ExperienceSource::Group(1)).unwrap().loading = true;
        sp.lists.get_mut(&ExperienceSource::Group(1)).unwrap().page = 0;
        sp.groups_arrived(Ok(vec![group(1), group(3)]));
        assert_eq!(rows(&sp, 2), None);
        sp.tx.send(Msg::Page(2, ExperienceSource::Group(1), 0, Err("HTTP 429".into()))).unwrap();
        sp.poll(&ctx);
        assert_eq!(rows(&sp, 1), Some(vec![11, 12]));
    }

    #[test]
    fn recent_display_name_prefers_fresh_experience_name_over_stale_default() {
        let mut sp = StartPage::default();
        sp.lists.insert(
            ExperienceSource::Mine,
            Paged {
                list: Some(Ok(vec![Experience {
                    id: 500,
                    name: "Dungeon Crawler".into(),
                    root_place_id: Some(501),
                    creator_id: 1,
                    creator_type: rustudio_account::CreatorKind::User,
                    creator_name: "goy_dev".into(),
                    updated: String::new(),
                    team_create: None,
                }])),
                page: 1,
                more: false,
                loading: false,
                refreshing: false,
            },
        );
        let stale_root = rustudio_account::CloudOrigin {
            universe_id: 500,
            place_id: 501,
            version: 1,
            name: "goy_dev's Place: 12022".into(),
            experience: "Baseplate".into(),
            root_place_id: 501,
            creator_id: 1,
            creator_type: rustudio_account::CreatorKind::User,
            creator_name: "goy_dev".into(),
            team_create: None,
            local_copy: false,
        };
        assert_eq!(sp.recent_display_name(&stale_root), "Dungeon Crawler");

        sp.rename_experience(500, "Dungeon Crawler 2");
        assert_eq!(sp.recent_display_name(&stale_root), "Dungeon Crawler 2");
        assert_eq!(sp.fresh_experience_name(500), Some("Dungeon Crawler 2"));

        // Subplace keeps its own name while tooltip/experience resolves fresh experience name.
        let subplace = rustudio_account::CloudOrigin {
            universe_id: 500,
            place_id: 502,
            version: 1,
            name: "Boss Room".into(),
            experience: "Baseplate".into(),
            root_place_id: 501,
            creator_id: 1,
            creator_type: rustudio_account::CreatorKind::User,
            creator_name: "goy_dev".into(),
            team_create: None,
            local_copy: false,
        };
        assert_eq!(sp.recent_display_name(&subplace), "Boss Room");
        assert_eq!(sp.fresh_experience_name(500), Some("Dungeon Crawler 2"));
    }

    #[test]
    fn poll_returns_fresh_pages_for_recent_cache_sync_and_drops_stale_gen() {
        let mut sp = StartPage { gen: 3, ..Default::default() };
        sp.lists.insert(ExperienceSource::Mine, Paged::fresh());
        sp.lists.get_mut(&ExperienceSource::Mine).unwrap().next_page();
        let ctx = egui::Context::default();

        // Stale generation message must be ignored.
        sp.tx
            .send(Msg::Page(
                2,
                ExperienceSource::Mine,
                0,
                Ok((
                    vec![Experience {
                        id: 600,
                        name: "Old Name".into(),
                        root_place_id: Some(601),
                        creator_id: 1,
                        creator_type: CreatorKind::User,
                        creator_name: "goy_dev".into(),
                        updated: String::new(),
                        team_create: None,
                    }],
                    false,
                )),
            ))
            .unwrap();
        // Current generation message is returned for persisting into PlaceCache.
        sp.tx
            .send(Msg::Page(
                3,
                ExperienceSource::Mine,
                0,
                Ok((
                    vec![Experience {
                        id: 600,
                        name: "Fresh Name".into(),
                        root_place_id: Some(601),
                        creator_id: 1,
                        creator_type: CreatorKind::User,
                        creator_name: "goy_dev".into(),
                        updated: String::new(),
                        team_create: None,
                    }],
                    false,
                )),
            ))
            .unwrap();

        let arrived = sp.poll(&ctx);
        assert_eq!(arrived.len(), 1);
        assert_eq!(arrived[0].name, "Fresh Name");

        let root = std::env::temp_dir().join(format!(
            "rustudio-start-page-sync-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cache = rustudio_account::PlaceCache { root: root.clone() };
        cache
            .remember(&rustudio_account::CloudOrigin {
                universe_id: 600,
                place_id: 601,
                version: 1,
                name: "goy_dev's Place: 113020".into(),
                experience: "Baseplate".into(),
                root_place_id: 601,
                creator_id: 1,
                creator_type: CreatorKind::User,
                creator_name: "goy_dev".into(),
                team_create: None,
                local_copy: false,
            })
            .unwrap();
        assert!(cache.sync_experience_names(&arrived).unwrap());
        let recent = cache.recent();
        assert_eq!(recent[0].origin.name, "Fresh Name");
        assert_eq!(recent[0].origin.experience, "Fresh Name");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Checks `doc` against values read from Studio's DataModel after it
    /// opened the template (offline Studio, 2026-11-11): (path of names,
    /// property, value as studio_diff::norm writes it).
    fn check(doc: &Document, want: &[(&str, &str, &str)]) {
        let mut bad = Vec::new();
        for (path, prop, value) in want {
            let mut r = doc.dom.root_ref();
            for step in path.split('/') {
                r = match doc.dom.get_by_ref(r).unwrap().children().iter().copied().find(|c| doc.dom.get_by_ref(*c).unwrap().name == step) {
                    Some(c) => c,
                    None => panic!("{path}: no {step}"),
                };
            }
            let got = doc.prop(r, prop).map(|v| super::studio_diff::norm(doc, &v)).unwrap_or_else(|| "<none>".into());
            if got != *value {
                bad.push(format!("{path}.{prop}: Studio {value}, rustudio {got}"));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// What all three blank templates share (Studio's values).
    const COMMON: &[(&str, &str, &str)] = &[
        ("Workspace", "CurrentCamera", "ref Camera"),
        ("Workspace", "Gravity", "196.2"),
        ("Workspace", "FallenPartsDestroyHeight", "-500"),
        ("Workspace", "StreamingEnabled", "true"),
        ("Workspace", "StreamingTargetRadius", "1024"),
        ("Workspace", "StreamingMinRadius", "64"),
        ("Workspace", "SignalBehavior", "enum 2"),
        ("Workspace/Camera", "FieldOfView", "70"),
        ("Workspace/Terrain", "WaterColor", "rgb 12 84 92"),
        ("Workspace/Terrain", "WaterReflectance", "1"),
        ("Workspace/Terrain", "WaterTransparency", "0.3"),
        ("Workspace/Terrain", "WaterWaveSize", "0.15"),
        ("Workspace/Terrain", "WaterWaveSpeed", "10"),
        ("Workspace/Terrain", "GrassLength", "0.7"),
        ("SoundService", "DistanceFactor", "3.33"),
        ("SoundService", "RespectFilteringEnabled", "true"),
        ("SoundService", "DefaultListenerLocation", "enum 3"),
        ("SoundService", "RolloffScale", "1"),
        ("StarterPlayer", "CharacterWalkSpeed", "16"),
        ("StarterPlayer", "CharacterJumpHeight", "7.2"),
        ("StarterPlayer", "CharacterJumpPower", "50"),
        ("StarterPlayer", "CharacterBreakJointsOnDeath", "false"),
        ("StarterPlayer", "CameraMinZoomDistance", "0.5"),
        ("StarterPlayer", "LoadCharacterAppearance", "true"),
        ("Players", "CharacterAutoLoads", "true"),
        ("TextChatService", "ChatVersion", "enum 1"),
        ("TextChatService", "CreateDefaultTextChannels", "true"),
        ("TextChatService/BubbleChatConfiguration", "TextSize", "20"),
        ("TextChatService/ChatWindowConfiguration", "TextSize", "18"),
        ("MaterialService", "Use2022MaterialsXml", "true"),
        ("Lighting", "Technology", "enum 3"),
        ("Lighting", "LightingStyle", "enum 1"),
        ("Lighting", "PrioritizeLightingQuality", "true"),
        ("Lighting", "ShadowSoftness", "0.2"),
        ("Lighting", "GlobalShadows", "true"),
        ("Lighting", "FogEnd", "100000"),
        ("Lighting", "FogColor", "rgb 192 192 192"),
        ("Lighting", "Outlines", "false"),
        ("Lighting", "ExposureCompensation", "0"),
    ];

    #[test]
    fn baseplate_is_studios() {
        let d = builtin(templates::DEFAULT_PLACE_ID);
        assert!(!d.dirty());
        assert_eq!(d.title, "Baseplate");
        check(&d, COMMON);
        check(
            &d,
            &[
                ("Workspace/Camera", "CFrame", "cf -19.6961 14.0916 -19.3039 | -0.7062 0.313 -0.6351 0 0.897 0.442 0.7081 0.3121 -0.6334"),
                ("Workspace/Baseplate", "Size", "v3 2048 16 2048"),
                ("Workspace/Baseplate", "CFrame", "cf 0 -8 0 | 1 0 0 0 1 0 0 0 1"),
                ("Workspace/Baseplate", "Color", "rgb 91 91 91"),
                ("Workspace/Baseplate", "Material", "enum 256"),
                ("Workspace/Baseplate", "TopSurface", "enum 0"),
                ("Workspace/Baseplate", "Locked", "true"),
                ("Workspace/Baseplate", "Anchored", "true"),
                ("Workspace/Baseplate/Texture", "Texture", "content \"rbxassetid://6372755229\""),
                ("Workspace/Baseplate/Texture", "Face", "enum 1"),
                ("Workspace/Baseplate/Texture", "StudsPerTileU", "8"),
                ("Workspace/Baseplate/Texture", "StudsPerTileV", "8"),
                ("Workspace/Baseplate/Texture", "Transparency", "0.8"),
                ("Workspace/Baseplate/Texture", "Color3", "rgb 0 0 0"),
                ("Workspace/SpawnLocation", "Size", "v3 12 1 12"),
                ("Workspace/SpawnLocation", "CFrame", "cf 0 0.5 0 | 1 0 0 0 1 0 0 0 1"),
                ("Workspace/SpawnLocation", "Color", "rgb 163 162 165"),
                ("Workspace/SpawnLocation", "Duration", "0"),
                ("Workspace/SpawnLocation", "Neutral", "true"),
                ("Workspace/SpawnLocation/Decal", "Texture", "content \"rbxasset://textures/SpawnLocation.png\""),
                ("Workspace/SpawnLocation/Decal", "Face", "enum 1"),
                ("Workspace/Terrain", "Decoration", "true"),
                ("Lighting", "Ambient", "rgb 70 70 70"),
                ("Lighting", "OutdoorAmbient", "rgb 70 70 70"),
                ("Lighting", "Brightness", "3"),
                ("Lighting", "TimeOfDay", "\"14:30:00\""),
                ("Lighting", "GeographicLatitude", "0"),
                ("Lighting", "EnvironmentDiffuseScale", "1"),
                ("Lighting", "EnvironmentSpecularScale", "1"),
                ("Lighting/Sky", "SkyboxBk", "content \"rbxassetid://6444884337\""),
                ("Lighting/Sky", "SkyboxDn", "content \"rbxassetid://6444884785\""),
                ("Lighting/Sky", "SkyboxUp", "content \"rbxassetid://6412503613\""),
                ("Lighting/Sky", "SunTextureId", "content \"rbxassetid://6196665106\""),
                ("Lighting/Sky", "MoonTextureId", "content \"rbxassetid://6444320592\""),
                ("Lighting/Sky", "SunAngularSize", "11"),
                ("Lighting/Sky", "MoonAngularSize", "11"),
                ("Lighting/Sky", "StarCount", "3000"),
                ("Lighting/Sky", "CelestialBodiesShown", "true"),
                ("Lighting/Atmosphere", "Density", "0.3"),
                ("Lighting/Atmosphere", "Offset", "0.25"),
                ("Lighting/Atmosphere", "Color", "rgb 199 199 199"),
                ("Lighting/Atmosphere", "Decay", "rgb 106 112 125"),
                ("Lighting/Atmosphere", "Glare", "0"),
                ("Lighting/Atmosphere", "Haze", "0"),
                ("Lighting/Bloom", "Intensity", "1"),
                ("Lighting/Bloom", "Size", "24"),
                ("Lighting/Bloom", "Threshold", "2"),
                ("Lighting/Bloom", "Enabled", "true"),
                ("Lighting/DepthOfField", "Enabled", "false"),
                ("Lighting/DepthOfField", "FarIntensity", "0.1"),
                ("Lighting/DepthOfField", "FocusDistance", "0.05"),
                ("Lighting/DepthOfField", "InFocusRadius", "30"),
                ("Lighting/DepthOfField", "NearIntensity", "0.75"),
                ("Lighting/SunRays", "Intensity", "0.01"),
                ("Lighting/SunRays", "Spread", "0.1"),
                ("Lighting/SunRays", "Enabled", "true"),
                ("Players", "MaxPlayers", "30"),
                ("Players", "PreferredPlayers", "30"),
                ("Players", "RespawnTime", "3"),
                ("Chat", "BubbleChatEnabled", "true"),
                ("Chat", "LoadDefaultChat", "true"),
                ("StarterPlayer", "CameraMaxZoomDistance", "128"),
                ("StarterPlayer", "CharacterUseJumpPower", "false"),
                ("StarterGui", "ScreenOrientation", "enum 4"),
            ],
        );
    }

    #[test]
    fn classic_baseplate_is_studios() {
        let d = builtin(templates::CLASSIC_BASEPLATE_PLACE_ID);
        assert_eq!(d.title, "Classic Baseplate");
        check(&d, COMMON);
        check(
            &d,
            &[
                ("Workspace/Baseplate", "Size", "v3 512 20 512"),
                ("Workspace/Baseplate", "CFrame", "cf 0 -10 0 | 1 0 0 0 1 0 0 0 1"),
                ("Workspace/Baseplate", "Color", "rgb 99 95 98"),
                ("Workspace/Baseplate", "TopSurface", "enum 3"),
                ("Workspace/Baseplate", "BottomSurface", "enum 4"),
                ("Workspace/Terrain", "Decoration", "false"),
                ("Lighting", "Ambient", "rgb 138 138 138"),
                ("Lighting", "OutdoorAmbient", "rgb 128 128 128"),
                ("Lighting", "Brightness", "2"),
                ("Lighting", "TimeOfDay", "\"14:00:00\""),
                ("Lighting", "GeographicLatitude", "41.7333"),
                ("Lighting", "EnvironmentDiffuseScale", "0"),
                ("Players", "MaxPlayers", "12"),
                ("Players", "RespawnTime", "5"),
                ("Chat", "BubbleChatEnabled", "false"),
                ("StarterPlayer", "CharacterUseJumpPower", "true"),
            ],
        );
        let ws = d.workspace().unwrap();
        let names: Vec<_> = d.dom.get_by_ref(ws).unwrap().children().iter().map(|r| d.dom.get_by_ref(*r).unwrap().name.clone()).collect();
        assert_eq!(names, ["Camera", "Baseplate", "Terrain"]);
        let l = d.find_child(d.dom.root_ref(), "Lighting").unwrap();
        assert!(d.dom.get_by_ref(l).unwrap().children().is_empty(), "Classic Baseplate's Lighting has no Sky or effects");
    }

    #[test]
    fn flat_terrain_is_studios() {
        let d = builtin(templates::FLAT_TERRAIN_PLACE_ID);
        assert_eq!(d.title, "Flat Terrain");
        check(&d, COMMON);
        check(
            &d,
            &[
                ("Workspace/Camera", "CFrame", "cf 58.4535 31.6316 -219.4025 | -0.113 0.2674 -0.9569 0 0.9631 0.2691 0.9936 0.0304 -0.1088"),
                ("Workspace/Terrain", "Decoration", "true"),
                ("Workspace/Terrain", "AcquisitionMethod", "enum 2"),
                ("Lighting", "Brightness", "3"),
                ("Lighting", "TimeOfDay", "\"14:30:00\""),
                ("Lighting/Atmosphere", "Density", "0.3"),
                ("Players", "MaxPlayers", "12"),
                ("Players", "PreferredPlayers", "1"),
                ("StarterPlayer", "CameraMaxZoomDistance", "400"),
            ],
        );
        let ws = d.workspace().unwrap();
        let names: Vec<_> = d.dom.get_by_ref(ws).unwrap().children().iter().map(|r| d.dom.get_by_ref(*r).unwrap().name.clone()).collect();
        assert_eq!(names, ["Camera", "Terrain"]);
        // Studio's ground: solid Grass, voxels x/z -256..255, y -14..1.
        let v = rustudio_core::terrain::Voxels::from_dom(&d.dom).unwrap().unwrap();
        assert_eq!(v.bounds(), Some(([-256, -14, -256], [255, 1, 255])));
        assert_eq!(v.count(), 512 * 16 * 512);
        let grass = rustudio_core::terrain::material_index("Grass").unwrap();
        for p in [[-256, -14, -256], [255, 1, 255], [0, 1, 0], [100, -7, -200]] {
            assert_eq!(v.get_raw(p), (grass, 255, 0), "{p:?}");
        }
        assert_eq!(v.get_raw([0, 2, 0]).0, 0);
    }

    #[test]
    fn template_list_is_studios() {
        let names: Vec<_> = templates::measured().into_iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            [
                "Baseplate", "Classic Baseplate", "Flat Terrain", "Platformer", "Laser Tag", "Boneheads", "UGC Homestore", "FPS System",
                "Racing", "Classic Obby", "Village", "Castle", "Suburban", "Pirate Island", "Starting Place", "Modern City"
            ]
        );
        let reply = r#"{"data":[{"gameTemplateType":"Generic","hasTutorials":false,"universe":{"id":28220420,"name":"Baseplate","rootPlaceId":95206881}},
            {"gameTemplateType":"Theme","hasTutorials":false,"universe":{"id":202770430,"name":"Village","rootPlaceId":520390648}},
            {"gameTemplateType":"Gameplay","universe":{"id":5557500170,"name":"Racing","rootPlaceId":16078915506}}]}"#;
        let l = templates::parse_list(reply).unwrap();
        assert_eq!(l, vec![info(95206881), info(520390648), info(16078915506)]);
        assert!(templates::parse_list(r#"{"data":[]}"#).is_err());
        // Only the blank three are built in.
        assert!(templates::new_place(&info(520390648), None).is_err());
    }

    #[test]
    fn template_place_file_opens_named_after_the_template() {
        let bp = builtin(templates::DEFAULT_PLACE_ID);
        let bytes = bp.encode_all(false).unwrap();
        let d = templates::new_place(&info(templates::DEFAULT_PLACE_ID), Some(&bytes)).unwrap();
        assert_eq!(d.title, "Baseplate");
        assert!(d.path.is_none() && d.cloud.is_none() && !d.dirty());
        check(&d, COMMON);

        // The template files as Roblox serves them: Lighting saved before
        // the lighting-style migration (ShadowMap, LightingStyle Realistic,
        // no marks). Studio opens them Soft and marked.
        let mut old = builtin(templates::DEFAULT_PLACE_ID);
        let l = old.find_child(old.dom.root_ref(), "Lighting").unwrap();
        let i = old.dom.get_by_ref_mut(l).unwrap();
        i.properties.remove(&rbx_dom_weak::ustr("Attributes"));
        i.properties.insert(rbx_dom_weak::ustr("LightingStyle"), rbx_dom_weak::types::Variant::Enum(rbx_dom_weak::types::Enum::from_u32(0)));
        let d = templates::new_place(&info(templates::DEFAULT_PLACE_ID), Some(&old.encode_all(false).unwrap())).unwrap();
        check(&d, &[("Lighting", "LightingStyle", "enum 1"), ("Lighting", "Technology", "enum 3")]);
        let l = d.find_child(d.dom.root_ref(), "Lighting").unwrap();
        match d.prop(l, "Attributes") {
            Some(rbx_dom_weak::types::Variant::Attributes(a)) => {
                assert_eq!(a.get("RBX_LightingTechnologyUnifiedMigration"), Some(&rbx_dom_weak::types::Variant::Bool(true)));
                assert_eq!(a.get("RBX_OriginalTechnologyOnFileLoad"), Some(&rbx_dom_weak::types::Variant::Int32(3)));
            }
            other => panic!("Lighting attributes: {other:?}"),
        }
    }

    /// RUSTUDIO_GEN_BUILTIN=<dir of studio-<placeId>.rbxlx dumps> cargo test
    /// generate_builtin_templates -- --ignored: rewrites start_page/builtin.rs.
    #[test]
    #[ignore]
    fn generate_builtin_templates() {
        let dir = std::path::PathBuf::from(std::env::var("RUSTUDIO_GEN_BUILTIN").expect("RUSTUDIO_GEN_BUILTIN"));
        let load = |id: u64| Document::open(&dir.join(format!("studio-{id}.rbxlx"))).unwrap();
        let (base, classic, flat) = (load(95206881), load(6560363541), load(95206192));
        let src = super::studio_diff::generate(&base, &[("CLASSIC_BASEPLATE", &classic), ("FLAT_TERRAIN", &flat)]);
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/start_page/builtin.rs"), src).unwrap();
    }

    /// RUSTUDIO_TEMPLATE_WRITE=<dir> cargo test write_builtin_templates --
    /// --ignored: the built-in templates as <placeId>.rbxl (screenshots).
    #[test]
    #[ignore]
    fn write_builtin_templates() {
        let dir = std::path::PathBuf::from(std::env::var("RUSTUDIO_TEMPLATE_WRITE").expect("RUSTUDIO_TEMPLATE_WRITE"));
        for id in [templates::DEFAULT_PLACE_ID, templates::CLASSIC_BASEPLATE_PLACE_ID, templates::FLAT_TERRAIN_PLACE_ID] {
            std::fs::write(dir.join(format!("{id}.rbxl")), builtin(id).encode_all(false).unwrap()).unwrap();
        }
        std::fs::write(dir.join("old-new-place.rbxl"), Document::new_place().encode_all(false).unwrap()).unwrap();
    }

    /// RUSTUDIO_TEMPLATE_DUMP=<Studio's .rbxlx of a template>
    /// RUSTUDIO_TEMPLATE=<name> cargo test studio_template_diff -- --ignored --nocapture
    #[test]
    #[ignore]
    fn studio_template_diff() {
        let path = std::env::var("RUSTUDIO_TEMPLATE_DUMP").expect("RUSTUDIO_TEMPLATE_DUMP");
        let name = std::env::var("RUSTUDIO_TEMPLATE").unwrap_or_else(|_| "Baseplate".into());
        let t = templates::measured().into_iter().find(|t| t.name == name).expect("template name");
        let studio = Document::open(std::path::Path::new(&path)).unwrap();
        // RUSTUDIO_TEMPLATE_OURS=<file>: how rustudio loads that file instead.
        let ours = match std::env::var("RUSTUDIO_TEMPLATE_OURS") {
            Ok(f) => Document::open(std::path::Path::new(&f)).unwrap(),
            Err(_) => templates::new_place(&t, None).unwrap(),
        };
        let (d, n) = super::studio_diff::diff(&studio, &ours, &[]);
        for (p, k, s, o) in &d {
            println!("DIFF {p} . {k}\n     studio {s}\n     ours   {o}");
        }
        println!("{} differences in {n} properties compared", d.len());
        if std::env::var("RUSTUDIO_TEMPLATE_VOXELS").is_ok() {
            for (label, doc) in [("studio", &studio), ("ours", &ours)] {
                let Some(t) = doc.workspace().and_then(|w| doc.find_child(w, "Terrain")) else { continue };
                if let Some(rbx_dom_weak::types::Variant::BinaryString(b)) = doc.prop(t, "SmoothGrid") {
                    for (y, m) in super::studio_diff::voxel_layers(b.as_ref()) {
                        println!("{label} y={y} {m:?}");
                    }
                }
            }
        }
    }
}
