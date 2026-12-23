//! Tab lifecycle and background-sleep policy.
//!
//! Sleep is an engine-resource decision: a sleeping tab keeps only metadata
//! (URL/title/pinned/audible) while its engine view/process can be released.
//! Active, pinned, and audible tabs are never auto-slept.

use serde::{Deserialize, Serialize};

pub type TabId = u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabStatus {
    Active,
    Background,
    Asleep,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SleepPolicy {
    /// Seconds a tab may sit in the background before sleeping.
    pub idle_secs: i64,
    /// Maximum number of awake background tabs kept around for instant
    /// switching. The oldest background tabs sleep first when exceeded.
    pub max_awake_background: usize,
    /// Pinned tabs are exempt unless this is explicitly enabled.
    pub sleep_pinned: bool,
    /// Audible tabs are exempt unless this is explicitly enabled.
    pub sleep_audible: bool,
}

/// Default idle time before a background tab sleeps (5 minutes).
pub const DEFAULT_TAB_SLEEP_SECS: i64 = 300;
/// Default ceiling on simultaneously awake background tabs.
pub const DEFAULT_MAX_AWAKE_BACKGROUND: usize = 4;

impl SleepPolicy {
    pub fn new(idle_secs: i64, max_awake_background: usize) -> Self {
        Self {
            // A negative idle window is meaningless; 0 means "sleep as soon
            // as a tab reaches the background". Resource ceilings (sleep
            // <= 300s, at most 4 awake background tabs) are enforced at the
            // settings boundary, not here, so tests/tools can still build
            // wider policies explicitly.
            idle_secs: idle_secs.max(0),
            max_awake_background,
            sleep_pinned: false,
            sleep_audible: false,
        }
    }
}

impl Default for SleepPolicy {
    fn default() -> Self {
        // 5 minutes idle, at most 4 awake background tabs.
        Self::new(DEFAULT_TAB_SLEEP_SECS, DEFAULT_MAX_AWAKE_BACKGROUND)
    }
}

/// One entry in a tab's shell-managed back/forward stack.
///
/// The three engines keep separate internal histories (and Servo/CEF
/// views are destroyed on an engine switch), so the shell owns this
/// stack: it is what makes Back work after switching engines, after
/// sleep/wake, and after an app restart (it is persisted with the
/// session). Scroll offsets ride along so returning to an entry can
/// restore the reading position.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    #[serde(default)]
    pub scroll_x: f64,
    #[serde(default)]
    pub scroll_y: f64,
}

/// Ceiling on shell history entries kept per tab.
pub const MAX_TAB_HISTORY_ENTRIES: usize = 50;

/// Shell-managed back/forward stack for one tab. See [`HistoryEntry`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabHistory {
    entries: Vec<HistoryEntry>,
    index: Option<usize>,
}

impl TabHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuild from persisted parts, clamping the index and dropping
    /// entries whose URL is not safe to reopen.
    pub fn from_parts(entries: Vec<HistoryEntry>, index: usize) -> Self {
        let mut entries: Vec<HistoryEntry> = entries
            .into_iter()
            .filter(|e| SessionSnapshot::is_restorable_url(&e.url))
            .collect();
        if entries.len() > MAX_TAB_HISTORY_ENTRIES {
            let excess = entries.len() - MAX_TAB_HISTORY_ENTRIES;
            entries.drain(..excess);
        }
        let index = if entries.is_empty() {
            None
        } else {
            Some(index.min(entries.len() - 1))
        };
        Self { entries, index }
    }

    pub fn entries(&self) -> &[HistoryEntry] {
        &self.entries
    }

    pub fn index(&self) -> Option<usize> {
        self.index
    }

    pub fn current(&self) -> Option<&HistoryEntry> {
        self.index.and_then(|i| self.entries.get(i))
    }

    pub fn can_back(&self) -> bool {
        self.index.is_some_and(|i| i > 0)
    }

    pub fn can_forward(&self) -> bool {
        self.index.is_some_and(|i| i + 1 < self.entries.len())
    }

    pub fn back_target(&self) -> Option<&HistoryEntry> {
        let i = self.index?;
        i.checked_sub(1).and_then(|p| self.entries.get(p))
    }

    pub fn forward_target(&self) -> Option<&HistoryEntry> {
        let i = self.index?;
        self.entries.get(i + 1)
    }

    /// Record that the tab is now showing `url`. A URL matching the
    /// previous/next entry is a back/forward move (engine-internal or
    /// shell-driven), the current URL is a reload/redirect settle,
    /// anything else truncates the forward stack and pushes — the
    /// same shape as a browser's session history.
    pub fn visit(&mut self, url: &str, title: &str) {
        let url = url.trim();
        if url.is_empty() {
            return;
        }
        if let Some(i) = self.index {
            if self.entries[i].url == url {
                if !title.trim().is_empty() {
                    self.entries[i].title = title.to_string();
                }
                return;
            }
            if i > 0 && self.entries[i - 1].url == url {
                self.index = Some(i - 1);
                if !title.trim().is_empty() {
                    self.entries[i - 1].title = title.to_string();
                }
                return;
            }
            if self.entries.get(i + 1).is_some_and(|e| e.url == url) {
                self.index = Some(i + 1);
                if !title.trim().is_empty() {
                    self.entries[i + 1].title = title.to_string();
                }
                return;
            }
            self.entries.truncate(i + 1);
        }
        self.entries.push(HistoryEntry {
            url: url.to_string(),
            title: title.to_string(),
            scroll_x: 0.0,
            scroll_y: 0.0,
        });
        if self.entries.len() > MAX_TAB_HISTORY_ENTRIES {
            let excess = self.entries.len() - MAX_TAB_HISTORY_ENTRIES;
            self.entries.drain(..excess);
        }
        self.index = Some(self.entries.len() - 1);
    }

    /// Remember the scroll position of the current entry (captured
    /// before an engine switch / navigation / sleep).
    pub fn set_current_scroll(&mut self, scroll_x: f64, scroll_y: f64) {
        if let Some(i) = self.index {
            if let Some(entry) = self.entries.get_mut(i) {
                entry.scroll_x = scroll_x.max(0.0);
                entry.scroll_y = scroll_y.max(0.0);
            }
        }
    }
}

/// One form field's restorable state. Password/file/hidden fields are
/// never captured (see [`PageSnapshot::capture_script`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FormFieldState {
    /// `i:<id>`, `n:<name>:<nth with that name>` or `x:<index>`.
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub checked: Option<bool>,
}

/// In-memory snapshot of a live page, captured just before its engine
/// view is destroyed (engine switch, sleep, shell back/forward) and
/// restored into whichever engine loads the same URL next.
///
/// `cookies` is the page's `document.cookie` string: only
/// non-HttpOnly cookies are visible to script, so this carries
/// JS-set cookies across engines but can never carry an HttpOnly
/// login cookie — those live in each engine's own persistent profile
/// (see `paths`) and only survive returning to the same engine.
/// Snapshots are never written to disk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PageSnapshot {
    pub url: String,
    #[serde(default)]
    pub scroll_x: f64,
    #[serde(default)]
    pub scroll_y: f64,
    #[serde(default)]
    pub form: Vec<FormFieldState>,
    #[serde(default)]
    pub cookies: String,
    /// localStorage entries carried across an engine switch (same
    /// origin only, capped). HttpOnly cookies cannot travel this
    /// way; they stay in the old engine's profile (sticky engine /
    /// switch back restores the session).
    #[serde(default)]
    pub local_storage: Vec<(String, String)>,
    #[serde(default)]
    pub session_storage: Vec<(String, String)>,
}

impl PageSnapshot {
    /// Parse the JSON string [`Self::capture_script`] returns, with
    /// size caps so a hostile page cannot hand the shell unbounded
    /// form data.
    pub fn from_json_str(raw: &str) -> Option<Self> {
        let mut snap: PageSnapshot = serde_json::from_str(raw).ok()?;
        if snap.url.trim().is_empty() {
            return None;
        }
        fn cap(s: &mut String, max: usize) {
            if s.len() > max {
                let mut end = max;
                while end > 0 && !s.is_char_boundary(end) { end -= 1; }
                s.truncate(end);
            }
        }
        snap.form.truncate(200);
        for field in &mut snap.form {
            cap(&mut field.key, 200);
            cap(&mut field.value, 10_000);
        }
        cap(&mut snap.cookies, 8_192);
        for store in [&mut snap.local_storage, &mut snap.session_storage] {
            store.truncate(200);
            for (k, v) in store.iter_mut() {
                cap(k, 500);
                cap(v, 20_000);
            }
        }
        snap.scroll_x = snap.scroll_x.max(0.0);
        snap.scroll_y = snap.scroll_y.max(0.0);
        Some(snap)
    }

    /// Script that reads scroll, form state and `document.cookie`
    /// and returns them as a JSON string. Password, file, hidden and
    /// button-like inputs are excluded by construction.
    pub fn capture_script() -> &'static str {
        r#"(function(){try{
var skip={password:1,file:1,hidden:1,submit:1,button:1,image:1,reset:1};
var els=document.querySelectorAll('input,textarea,select');
var form=[],counts={};
for(var i=0;i<els.length&&form.length<200;i++){var el=els[i];
var type=(el.type||'').toLowerCase();if(skip[type])continue;
var key;
if(el.id){key='i:'+el.id;}
else if(el.name){var n=counts[el.name]||0;counts[el.name]=n+1;key='n:'+el.name+':'+n;}
else{key='x:'+i;}
var f={key:key,value:String(el.value==null?'':el.value).slice(0,10000)};
if(type==='checkbox'||type==='radio')f.checked=!!el.checked;
form.push(f);}
function dump(st){var out=[];try{for(var i=0;i<st.length&&out.length<200;i++){
var k=st.key(i);if(k==null)continue;out.push([String(k).slice(0,500),
String(st.getItem(k)||'').slice(0,20000)]);}}catch(e){}return out;}
return JSON.stringify({url:location.href,scroll_x:window.scrollX||0,
scroll_y:window.scrollY||0,form:form,cookies:'',
local_storage:dump(window.localStorage),session_storage:dump(window.sessionStorage)});
}catch(e){return '';}})()"#
    }

    /// Script that restores this snapshot into the freshly loaded
    /// page: injects carried cookies that are not already present,
    /// refills form fields, restores scroll (twice — once now, once
    /// after late layout). Returns a JSON string `{"injected":n}` so
    /// the shell knows whether a reload is needed for the server to
    /// see the injected cookies.
    pub fn restore_script(&self, _inject_cookies: bool) -> String {
        // NEVER inject snapshot cookies (PhiShadow 23/12/2026: Google
        // CookieMismatch on BOTH WebKit and CEF). `document.cookie`
        // strips Domain/Secure/SameSite/HttpOnly, so re-setting those
        // name=value pairs creates host-only duplicates next to the
        // engine profile's real domain cookies; Google then sees an
        // inconsistent cookie set and answers CookieMismatch. Login
        // cookies belong to each engine's persistent profile only.
        // Storage restore is also skipped for auth/Google origins.
        let sensitive = crate::engine::is_sensitive_auth_url(&self.url)
            || crate::engine::is_google_family_url(&self.url);
        let empty: Vec<(String, String)> = Vec::new();
        let payload = serde_json::json!({
            "scroll_x": self.scroll_x,
            "scroll_y": self.scroll_y,
            "form": self.form,
            "cookies": "",
            "local_storage": if sensitive { &empty } else { &self.local_storage },
            "session_storage": if sensitive { &empty } else { &self.session_storage },
        });
        format!(
            r#"(function(){{try{{
var snap={payload};
var injected=0;
if(snap.cookies){{
var have={{}};
(document.cookie||'').split(';').forEach(function(p){{
var eq=p.indexOf('=');if(eq>0)have[p.slice(0,eq).trim()]=1;}});
snap.cookies.split(';').forEach(function(p){{
var eq=p.indexOf('=');if(eq<=0)return;
var name=p.slice(0,eq).trim();if(!name)return;
document.cookie=name+'='+p.slice(eq+1).trim()+'; path=/';injected++;}});}}
function load(st,pairs){{try{{(pairs||[]).forEach(function(kv){{
st.setItem(kv[0],kv[1]);}});}}catch(e){{}}}}
load(window.localStorage,snap.local_storage);
load(window.sessionStorage,snap.session_storage);
var els=document.querySelectorAll('input,textarea,select');
var byKey={{}},counts={{}};
for(var i=0;i<els.length;i++){{var el=els[i];
if(el.id)byKey['i:'+el.id]=el;
if(el.name){{var n=counts[el.name]||0;counts[el.name]=n+1;
byKey['n:'+el.name+':'+n]=el;}}
byKey['x:'+i]=el;}}
(snap.form||[]).forEach(function(f){{var el=byKey[f.key];if(!el)return;
var type=(el.type||'').toLowerCase();
if(type==='password'||type==='file')return;
if(f.checked!==null&&f.checked!==undefined&&(type==='checkbox'||type==='radio')){{
el.checked=!!f.checked;}}
else if(el.value!==f.value){{el.value=f.value;}}
el.dispatchEvent(new Event('input',{{bubbles:true}}));
el.dispatchEvent(new Event('change',{{bubbles:true}}));}});
var sx=snap.scroll_x||0,sy=snap.scroll_y||0;
if(sx||sy){{window.scrollTo(sx,sy);
setTimeout(function(){{window.scrollTo(sx,sy);}},350);}}
return JSON.stringify({{injected:injected}});
}}catch(e){{return JSON.stringify({{injected:0}});}}}})()"#
        )
    }
}

/// One tab as persisted for session restore. Only metadata is stored; a
/// restored background tab starts asleep so relaunching never spawns a
/// renderer per tab. `preference` (the tab's engine choice) and the
/// shell history stack persist too, so a tab that was logged in on
/// Chromium comes back on Chromium — with its Back stack — instead of
/// silently landing on the default engine logged out.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    #[serde(default)]
    pub preference: String,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
    #[serde(default)]
    pub history_index: usize,
}

/// A whole browsing session: tab order plus which tab was active.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub tabs: Vec<SessionTab>,
    /// Index into `tabs` of the active tab; clamped on restore.
    pub active_index: usize,
    pub saved_at: i64,
}

impl SessionSnapshot {
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// URLs that are safe to reopen automatically. `javascript:`/`data:`
    /// pages are never restored (Chrome does the same); internal pages and
    /// ordinary web/file pages are. Anything with embedded whitespace or
    /// control characters, or an empty remainder after the scheme, is
    /// rejected too — those are classic ways to smuggle a dangerous scheme
    /// past a prefix check.
    pub fn is_restorable_url(url: &str) -> bool {
        let trimmed = url.trim();
        if trimmed.is_empty() || trimmed.chars().any(|c| c <= ' ' || c == '\u{7f}') {
            return false;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower == "about:blank" {
            return true;
        }
        ["http://", "https://", "file://", "shadow://"]
            .iter()
            .any(|scheme| {
                lower
                    .strip_prefix(scheme)
                    .is_some_and(|rest| !rest.is_empty())
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabState {
    pub id: TabId,
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub audible: bool,
    pub status: TabStatus,
    /// When the tab was last active, or when it entered the background.
    pub last_active_at: i64,
}

impl TabState {
    pub fn is_asleep(&self) -> bool {
        self.status == TabStatus::Asleep
    }
}

/// Default ceiling on remembered closed tabs (Ctrl+Shift+T history).
pub const DEFAULT_MAX_CLOSED_TABS: usize = 25;

/// Metadata for one closed tab, kept on the reopen stack. Only metadata is
/// stored — no engine view, scroll position, or form state — and only for
/// URLs [`SessionSnapshot::is_restorable_url`] accepts, so an unsafe page
/// (`javascript:`, `data:`, …) can never come back via reopen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    /// Position the tab occupied when closed; reopening inserts there,
    /// clamped to the current tab count.
    pub index: usize,
    /// Whether it was the active tab when closed.
    pub was_active: bool,
    pub closed_at: i64,
}

#[derive(Clone, Debug)]
pub struct TabManager {
    tabs: Vec<TabState>,
    active: Option<TabId>,
    next_id: TabId,
    policy: SleepPolicy,
    /// Closed-tab stack, oldest first: the last entry is the next one
    /// [`Self::reopen_closed_tab`] restores (LIFO, like Chrome).
    closed: Vec<ClosedTab>,
    max_closed: usize,
}

impl TabManager {
    pub fn new(policy: SleepPolicy) -> Self {
        Self {
            tabs: Vec::new(),
            active: None,
            next_id: 1,
            policy,
            closed: Vec::new(),
            max_closed: DEFAULT_MAX_CLOSED_TABS,
        }
    }

    pub fn policy(&self) -> &SleepPolicy {
        &self.policy
    }

    pub fn set_policy(&mut self, policy: SleepPolicy) {
        self.policy = policy;
    }

    pub fn active_id(&self) -> Option<TabId> {
        self.active
    }

    pub fn tabs(&self) -> &[TabState] {
        &self.tabs
    }

    pub fn get(&self, id: TabId) -> Option<&TabState> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: TabId) -> Option<&mut TabState> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Open a tab. When `activate` is true it becomes active immediately and
    /// any previously active tab becomes a background tab at `now`.
    pub fn open(
        &mut self,
        url: impl Into<String>,
        title: impl Into<String>,
        now: i64,
        activate: bool,
    ) -> TabId {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let status = if activate || self.active.is_none() {
            if let Some(prev) = self.active {
                if let Some(prev_tab) = self.get_mut(prev) {
                    if prev_tab.status == TabStatus::Active {
                        prev_tab.status = TabStatus::Background;
                        prev_tab.last_active_at = now;
                    }
                }
            }
            self.active = Some(id);
            TabStatus::Active
        } else {
            TabStatus::Background
        };
        self.tabs.push(TabState {
            id,
            url: url.into(),
            title: title.into(),
            pinned: false,
            audible: false,
            status,
            last_active_at: now,
        });
        id
    }

    /// Activate a tab. Wakes it if asleep, and marks the previous active tab
    /// as a background tab whose idle timer starts now. Returns the id of the
    /// previously active tab when it changed.
    pub fn select(&mut self, id: TabId, now: i64) -> Option<TabId> {
        if !self.tabs.iter().any(|t| t.id == id) {
            return None;
        }
        let previous = self.active.filter(|p| *p != id);
        if let Some(prev) = previous {
            if let Some(prev_tab) = self.get_mut(prev) {
                prev_tab.status = TabStatus::Background;
                prev_tab.last_active_at = now;
            }
        }
        self.active = Some(id);
        if let Some(tab) = self.get_mut(id) {
            tab.status = TabStatus::Active;
            tab.last_active_at = now;
        }
        previous
    }

    /// Close a tab. If it was active, the neighbour on the right (or left)
    /// becomes active and wakes up. Returns the new active tab id. The tab's
    /// metadata goes onto the closed-tab stack (see
    /// [`Self::reopen_closed_tab`]) unless its URL is not safe to reopen.
    pub fn close(&mut self, id: TabId, now: i64) -> Option<TabId> {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return self.active;
        };
        let tab = self.tabs.remove(pos);
        self.push_closed_tab(ClosedTab {
            url: tab.url,
            title: tab.title,
            pinned: tab.pinned,
            index: pos,
            was_active: self.active == Some(id),
            closed_at: now,
        });
        if self.active == Some(id) {
            self.active = None;
            if self.tabs.is_empty() {
                return None;
            }
            let next_pos = pos.min(self.tabs.len() - 1);
            let next_id = self.tabs[next_pos].id;
            self.select(next_id, now);
            return Some(next_id);
        }
        self.active
    }

    /// Remember a closed tab for reopening. Returns false (and stores
    /// nothing) when the URL is not safe to reopen or the stack limit is 0.
    /// When the stack is full the oldest entry is dropped. The stored URL
    /// is trimmed; duplicates are kept, matching browser behaviour.
    pub fn push_closed_tab(&mut self, mut entry: ClosedTab) -> bool {
        if self.max_closed == 0 || !SessionSnapshot::is_restorable_url(&entry.url) {
            return false;
        }
        entry.url = entry.url.trim().to_string();
        self.closed.push(entry);
        self.trim_closed();
        true
    }

    fn trim_closed(&mut self) {
        if self.closed.len() > self.max_closed {
            let excess = self.closed.len() - self.max_closed;
            self.closed.drain(..excess);
        }
    }

    /// Closed tabs still available to reopen, oldest first — the last entry
    /// is the next one [`Self::reopen_closed_tab`] restores.
    pub fn closed_tabs(&self) -> &[ClosedTab] {
        &self.closed
    }

    pub fn closed_tab_count(&self) -> usize {
        self.closed.len()
    }

    pub fn can_reopen_closed_tab(&self) -> bool {
        !self.closed.is_empty()
    }

    /// The tab Ctrl+Shift+T would reopen next, without consuming it.
    pub fn peek_closed_tab(&self) -> Option<&ClosedTab> {
        self.closed.last()
    }

    pub fn max_closed_tabs(&self) -> usize {
        self.max_closed
    }

    /// Set the closed-tab stack limit (0 disables remembering closed tabs).
    /// Shrinking trims the oldest entries immediately.
    pub fn set_max_closed_tabs(&mut self, limit: usize) {
        self.max_closed = limit;
        self.trim_closed();
    }

    pub fn clear_closed_tabs(&mut self) {
        self.closed.clear();
    }

    /// Reopen the most recently closed tab (LIFO). It is inserted at its
    /// original index (clamped), keeps its pinned flag, gets a fresh id,
    /// and becomes active — the previously active tab goes to the
    /// background at `now`. Returns the new tab id, or `None` when the
    /// stack is empty.
    pub fn reopen_closed_tab(&mut self, now: i64) -> Option<TabId> {
        self.reopen_closed_tab_at(0, now)
    }

    /// Reopen a specific entry: `from_newest` counts back from the most
    /// recently closed tab (0 = newest), matching a history-menu listing.
    /// Out-of-range values return `None` and consume nothing.
    pub fn reopen_closed_tab_at(&mut self, from_newest: usize, now: i64) -> Option<TabId> {
        loop {
            let pos = self.closed.len().checked_sub(1 + from_newest)?;
            let entry = self.closed.remove(pos);
            // Entries are validated on push; re-check anyway so a stack
            // restored from elsewhere can never resurrect an unsafe URL.
            // A rejected entry is dropped and the next one is tried.
            if !SessionSnapshot::is_restorable_url(&entry.url) {
                continue;
            }
            if let Some(prev) = self.active {
                if let Some(prev_tab) = self.get_mut(prev) {
                    if prev_tab.status == TabStatus::Active {
                        prev_tab.status = TabStatus::Background;
                        prev_tab.last_active_at = now;
                    }
                }
            }
            let id = self.next_id;
            self.next_id = self.next_id.saturating_add(1);
            let insert_at = entry.index.min(self.tabs.len());
            self.tabs.insert(
                insert_at,
                TabState {
                    id,
                    url: entry.url,
                    title: entry.title,
                    pinned: entry.pinned,
                    audible: false,
                    status: TabStatus::Active,
                    last_active_at: now,
                },
            );
            self.active = Some(id);
            return Some(id);
        }
    }

    pub fn set_asleep(&mut self, id: TabId, asleep: bool) -> bool {
        if self.active == Some(id) && asleep {
            // The active tab is never considered asleep.
            return false;
        }
        let Some(tab) = self.get_mut(id) else {
            return false;
        };
        if asleep {
            if tab.status == TabStatus::Asleep {
                return false;
            }
            tab.status = TabStatus::Asleep;
        } else if tab.status == TabStatus::Asleep {
            tab.status = TabStatus::Background;
        }
        true
    }

    /// Mark a tab as the active one to be woken after `select` (helper for UI
    /// bookkeeping). Select already does this.
    pub fn set_pinned(&mut self, id: TabId, pinned: bool) {
        if let Some(tab) = self.get_mut(id) {
            tab.pinned = pinned;
        }
    }

    pub fn set_audible(&mut self, id: TabId, audible: bool) {
        if let Some(tab) = self.get_mut(id) {
            tab.audible = audible;
        }
    }

    pub fn update_meta(&mut self, id: TabId, url: Option<&str>, title: Option<&str>) {
        if let Some(tab) = self.get_mut(id) {
            if let Some(u) = url {
                tab.url = u.to_string();
            }
            if let Some(t) = title {
                tab.title = t.to_string();
            }
        }
    }

    fn eligible_for_sleep(&self, tab: &TabState) -> bool {
        tab.status == TabStatus::Background
            && (self.policy.sleep_pinned || !tab.pinned)
            && (self.policy.sleep_audible || !tab.audible)
    }

    /// Oldest-first list of background tabs that should sleep at `now`.
    ///
    /// Two independent rules, whichever bites first:
    /// - idle: background for at least `policy.idle_secs` (300s default);
    /// - budget: at most `policy.max_awake_background` (4 default) awake
    ///   background tabs in total. Pinned/audible tabs are never slept, but
    ///   they do consume budget, so exempt tabs cannot push the awake
    ///   background count past the ceiling.
    pub fn tabs_to_sleep(&self, now: i64) -> Vec<TabId> {
        let exempt_awake = self
            .tabs
            .iter()
            .filter(|t| t.status == TabStatus::Background && !self.eligible_for_sleep(t))
            .count();
        let budget = self
            .policy
            .max_awake_background
            .saturating_sub(exempt_awake);

        let mut eligible: Vec<&TabState> = self
            .tabs
            .iter()
            .filter(|t| self.eligible_for_sleep(t))
            .collect();
        eligible.sort_by_key(|t| (t.last_active_at, t.id));

        let idle_for = |t: &TabState| now.saturating_sub(t.last_active_at);
        let within_idle = eligible
            .iter()
            .filter(|t| idle_for(t) < self.policy.idle_secs)
            .count();
        // Keep the newest `budget` of the recently-active tabs.
        let recent_to_sleep = within_idle.saturating_sub(budget);

        let mut sleep = Vec::new();
        let mut recent_considered = 0usize;
        for tab in eligible {
            if idle_for(tab) >= self.policy.idle_secs {
                sleep.push(tab.id);
            } else {
                recent_considered += 1;
                if recent_considered <= recent_to_sleep {
                    sleep.push(tab.id);
                }
            }
        }
        sleep
    }

    /// Sleep every tab [`Self::tabs_to_sleep`] selects; returns the ids that
    /// actually transitioned so the UI can release their engine views.
    pub fn apply_sleep(&mut self, now: i64) -> Vec<TabId> {
        let due = self.tabs_to_sleep(now);
        due.into_iter()
            .filter(|id| self.set_asleep(*id, true))
            .collect()
    }

    /// Next timestamp at which a tab becomes idle-eligible for sleep, if any.
    pub fn next_idle_deadline(&self) -> Option<i64> {
        self.tabs
            .iter()
            .filter(|t| self.eligible_for_sleep(t))
            .map(|t| t.last_active_at.saturating_add(self.policy.idle_secs))
            .min()
    }

    /// Move a tab to a new position (clamped). Active identity is preserved.
    pub fn move_tab(&mut self, id: TabId, new_index: usize) -> bool {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return false;
        };
        let target = new_index.min(self.tabs.len().saturating_sub(1));
        if pos != target {
            let tab = self.tabs.remove(pos);
            self.tabs.insert(target, tab);
        }
        true
    }

    /// Duplicate a tab next to the original. The copy starts in the
    /// background (asleep state is not inherited: it has no engine view yet,
    /// but it also must not steal focus) and keeps the pinned flag.
    pub fn duplicate(&mut self, id: TabId, now: i64) -> Option<TabId> {
        let pos = self.tabs.iter().position(|t| t.id == id)?;
        let src = self.tabs[pos].clone();
        let new_id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.tabs.insert(
            pos + 1,
            TabState {
                id: new_id,
                url: src.url,
                title: src.title,
                pinned: src.pinned,
                audible: false,
                status: TabStatus::Background,
                last_active_at: now,
            },
        );
        Some(new_id)
    }

    /// Snapshot the session for persistence (see [`SessionSnapshot`]).
    pub fn snapshot(&self, saved_at: i64) -> SessionSnapshot {
        let active_index = self
            .active
            .and_then(|id| self.tabs.iter().position(|t| t.id == id))
            .unwrap_or(0);
        SessionSnapshot {
            tabs: self
                .tabs
                .iter()
                .map(|t| SessionTab {
                    url: t.url.clone(),
                    title: t.title.clone(),
                    pinned: t.pinned,
                    ..Default::default()
                })
                .collect(),
            active_index,
            saved_at,
        }
    }

    /// Rebuild a manager from a snapshot. The previously active tab comes
    /// back active; every other tab starts asleep so restore spawns at most
    /// one renderer. Non-restorable URLs are dropped and `active_index` is
    /// clamped to the surviving tabs.
    pub fn restore(snapshot: &SessionSnapshot, policy: SleepPolicy, now: i64) -> Self {
        let mut mgr = TabManager::new(policy);
        let kept: Vec<&SessionTab> = snapshot
            .tabs
            .iter()
            .filter(|t| SessionSnapshot::is_restorable_url(&t.url))
            .collect();
        if kept.is_empty() {
            return mgr;
        }
        // Map the saved active index onto the kept tabs: if the active tab
        // itself was dropped, fall back to the nearest surviving neighbour.
        let saved_active = snapshot.active_index.min(snapshot.tabs.len() - 1);
        let active_pos = if SessionSnapshot::is_restorable_url(&snapshot.tabs[saved_active].url) {
            snapshot.tabs[..=saved_active]
                .iter()
                .filter(|t| SessionSnapshot::is_restorable_url(&t.url))
                .count()
                - 1
        } else {
            kept.len() - 1
        };
        for (i, tab) in kept.iter().enumerate() {
            let id = mgr.next_id;
            mgr.next_id = mgr.next_id.saturating_add(1);
            let is_active = i == active_pos;
            if is_active {
                mgr.active = Some(id);
            }
            mgr.tabs.push(TabState {
                id,
                url: tab.url.clone(),
                title: tab.title.clone(),
                pinned: tab.pinned,
                audible: false,
                status: if is_active {
                    TabStatus::Active
                } else {
                    TabStatus::Asleep
                },
                last_active_at: now,
            });
        }
        mgr
    }

    pub fn awake_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| t.status != TabStatus::Asleep)
            .count()
    }

    pub fn asleep_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| t.status == TabStatus::Asleep)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mgr(idle: i64, max_bg: usize) -> TabManager {
        TabManager::new(SleepPolicy::new(idle, max_bg))
    }

    #[test]
    fn active_tab_never_sleeps() {
        let mut m = mgr(10, 4);
        let a = m.open("https://a.example", "A", 0, true);
        assert_eq!(m.tabs_to_sleep(10_000), Vec::<TabId>::new());
        assert!(!m.set_asleep(a, true));
    }

    #[test]
    fn background_tab_sleeps_after_idle_threshold() {
        let mut m = mgr(30, 4);
        let a = m.open("https://a.example", "A", 0, true);
        let b = m.open("https://b.example", "B", 0, true);
        assert_eq!(m.active_id(), Some(b));
        assert_eq!(m.tabs_to_sleep(29), Vec::<TabId>::new());
        assert_eq!(m.tabs_to_sleep(30), vec![a]);
        assert!(m.set_asleep(a, true));
        assert!(m.get(a).unwrap().is_asleep());
        assert!(
            m.tabs_to_sleep(31).is_empty(),
            "already sleeping tabs are not returned again"
        );
        // Selecting the sleeping tab wakes it up.
        m.select(a, 40);
        assert_eq!(m.get(a).unwrap().status, TabStatus::Active);
        assert_eq!(m.get(b).unwrap().status, TabStatus::Background);
        assert_eq!(m.get(b).unwrap().last_active_at, 40);
    }

    #[test]
    fn pinned_and_audible_tabs_are_exempt_by_default() {
        let mut m = mgr(10, 0);
        let a = m.open("https://a.example", "A", 0, true);
        let b = m.open("https://b.example", "B", 0, false);
        let c = m.open("https://c.example", "C", 0, false);
        let d = m.open("https://d.example", "D", 0, true); // d active; a background
        m.set_pinned(a, true);
        m.set_audible(c, true);
        let due = m.tabs_to_sleep(100);
        assert!(!due.contains(&a), "pinned tab must not sleep");
        assert!(!due.contains(&c), "audible tab must not sleep");
        assert!(!due.contains(&d), "active tab must not sleep");
        assert!(due.contains(&b));
        assert_eq!(due, vec![b]);
        // Policy override can opt in.
        let mut policy = m.policy().clone();
        policy.sleep_pinned = true;
        policy.sleep_audible = true;
        m.set_policy(policy);
        let due = m.tabs_to_sleep(100);
        assert!(due.contains(&a));
        assert!(due.contains(&c));
        assert!(due.contains(&b));
    }

    #[test]
    fn max_awake_background_bounds_recent_tabs() {
        let mut m = mgr(1000, 2);
        let a = m.open("a", "A", 0, true);
        let b = m.open("b", "B", 10, true);
        let c = m.open("c", "C", 20, true);
        let d = m.open("d", "D", 30, true);
        let e = m.open("e", "E", 50, true); // e active at 50; d background at 50
                                            // Background: a(bg at 10), b(bg at 20), c(bg at 30), d(bg at 50).
                                            // Budget is 2, so oldest a and b sleep even though under idle limit.
        assert_eq!(m.tabs_to_sleep(60), vec![a, b]);
        assert!(m.tabs_to_sleep(60).len() <= 2 + 0);
        // Once a and b sleep, c/d stay awake.
        m.set_asleep(a, true);
        m.set_asleep(b, true);
        assert_eq!(m.tabs_to_sleep(60), Vec::<TabId>::new());
        let _ = (d, e);
    }

    #[test]
    fn switching_resets_background_timer() {
        let mut m = mgr(30, 10);
        let a = m.open("a", "A", 0, true);
        let b = m.open("b", "B", 5, true);
        // At t=35 a has been background 30s, b active.
        assert_eq!(m.tabs_to_sleep(35), vec![a]);
        // Switch back to a at 35, b becomes background at 35.
        m.select(a, 35);
        assert!(m.tabs_to_sleep(50).is_empty());
        assert_eq!(m.tabs_to_sleep(65), vec![b]);
    }

    #[test]
    fn closing_active_tab_selects_neighbour() {
        let mut m = mgr(30, 4);
        let a = m.open("a", "A", 0, true);
        let b = m.open("b", "B", 0, true);
        let c = m.open("c", "C", 0, true);
        assert_eq!(m.close(b, 5), Some(c));
        assert_eq!(m.active_id(), Some(c));
        assert_eq!(m.close(c, 6), Some(a));
        assert_eq!(m.close(a, 7), None);
        assert!(m.is_empty());
    }

    #[test]
    fn open_in_background_does_not_steal_active() {
        let mut m = mgr(30, 4);
        let a = m.open("a", "A", 0, true);
        let b = m.open("b", "B", 5, false);
        assert_eq!(m.active_id(), Some(a));
        assert_eq!(m.get(b).unwrap().status, TabStatus::Background);
        // Because last_active_at is 5, its idle deadline is 35.
        assert_eq!(m.tabs_to_sleep(34), Vec::<TabId>::new());
        assert_eq!(m.tabs_to_sleep(35), vec![b]);
    }

    #[test]
    fn metadata_and_counts() {
        let mut m = mgr(30, 4);
        let a = m.open("shadow://home", "Tab mới", 0, true);
        let b = m.open("https://b.example", "B", 0, true);
        m.update_meta(b, Some("https://b.example/new"), Some("B mới"));
        assert_eq!(m.get(b).unwrap().url, "https://b.example/new");
        assert_eq!(m.get(b).unwrap().title, "B mới");
        // a is the only background tab, so its idle deadline is t=30.
        assert_eq!(m.next_idle_deadline(), Some(30));
        m.set_asleep(a, true);
        assert_eq!(m.awake_count(), 1);
        assert_eq!(m.asleep_count(), 1);
        assert_eq!(m.next_idle_deadline(), None);
        let _ = a;
    }

    #[test]
    fn default_policy_is_300s_and_four_background() {
        let p = SleepPolicy::default();
        assert_eq!(p.idle_secs, 300);
        assert_eq!(p.max_awake_background, 4);
        assert_eq!(SleepPolicy::new(-5, 4).idle_secs, 0);
    }

    #[test]
    fn exempt_tabs_consume_awake_background_budget() {
        // Ceiling is 4 awake background tabs total: 2 pinned stay awake, so
        // only the 2 newest ordinary background tabs may stay awake.
        let mut m = mgr(300, 4);
        let mut ids = Vec::new();
        for i in 0..7 {
            ids.push(m.open(format!("https://{i}.example"), "T", i * 10, true));
        }
        // ids[6] active; ids[0..6] background, oldest first.
        m.set_pinned(ids[0], true);
        m.set_pinned(ids[1], true);
        let due = m.tabs_to_sleep(100);
        assert_eq!(due, vec![ids[2], ids[3]]);
        let slept = m.apply_sleep(100);
        assert_eq!(slept, due);
        let awake_bg = m
            .tabs()
            .iter()
            .filter(|t| t.status == TabStatus::Background)
            .count();
        assert_eq!(awake_bg, 4);
        // Applying again is a no-op.
        assert!(m.apply_sleep(100).is_empty());
    }

    #[test]
    fn snapshot_restore_roundtrip_starts_background_asleep() {
        let mut m = mgr(300, 4);
        let a = m.open("https://a.example/", "A", 0, true);
        let b = m.open("https://b.example/", "B", 1, true);
        let _c = m.open("shadow://home", "Tab mới", 2, false);
        m.set_pinned(a, true);
        m.select(b, 3);
        let snap = m.snapshot(1_000);
        assert_eq!(snap.active_index, 1);
        assert_eq!(snap.tabs.len(), 3);
        assert!(snap.tabs[0].pinned);

        let restored = TabManager::restore(&snap, SleepPolicy::default(), 2_000);
        assert_eq!(restored.len(), 3);
        assert_eq!(restored.tabs()[1].url, "https://b.example/");
        assert_eq!(restored.active_id(), Some(restored.tabs()[1].id));
        assert_eq!(restored.tabs()[0].status, TabStatus::Asleep);
        assert!(restored.tabs()[0].pinned);
        assert_eq!(restored.tabs()[2].status, TabStatus::Asleep);
        assert_eq!(
            restored.awake_count(),
            1,
            "restore spawns at most one renderer"
        );
        // Fresh ids do not collide with restored ones.
        let mut restored = restored;
        let new_id = restored.open("https://d.example/", "D", 2_001, false);
        assert!(restored.tabs().iter().filter(|t| t.id == new_id).count() == 1);
    }

    #[test]
    fn restore_drops_unsafe_urls_and_clamps_active() {
        let snap = SessionSnapshot {
            tabs: vec![
                SessionTab {
                    url: "javascript:alert(1)".into(),
                    title: "x".into(),
                    pinned: false,
                    ..Default::default()
                },
                SessionTab {
                    url: "https://ok.example/".into(),
                    title: "OK".into(),
                    pinned: false,
                    ..Default::default()
                },
                SessionTab {
                    url: "data:text/html,hi".into(),
                    title: "d".into(),
                    pinned: false,
                    ..Default::default()
                },
            ],
            active_index: 99,
            saved_at: 0,
        };
        let restored = TabManager::restore(&snap, SleepPolicy::default(), 10);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored.tabs()[0].url, "https://ok.example/");
        assert_eq!(restored.tabs()[0].status, TabStatus::Active);

        let empty = SessionSnapshot {
            tabs: Vec::new(),
            active_index: 0,
            saved_at: 0,
        };
        let restored = TabManager::restore(&empty, SleepPolicy::default(), 10);
        assert!(restored.is_empty());
        assert_eq!(restored.active_id(), None);
    }

    #[test]
    fn move_and_duplicate_keep_active_identity() {
        let mut m = mgr(300, 4);
        let a = m.open("a", "A", 0, true);
        let b = m.open("b", "B", 0, true);
        let c = m.open("c", "C", 0, false);
        assert!(m.move_tab(c, 0));
        assert_eq!(
            m.tabs().iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![c, a, b]
        );
        assert_eq!(m.active_id(), Some(b));
        assert!(m.move_tab(c, 99), "index clamps to the end");
        assert_eq!(m.tabs().last().unwrap().id, c);
        assert!(!m.move_tab(999, 0));

        m.set_pinned(a, true);
        let copy = m.duplicate(a, 5).unwrap();
        assert_ne!(copy, a);
        assert_eq!(m.get(copy).unwrap().url, "a");
        assert!(m.get(copy).unwrap().pinned);
        assert_eq!(m.get(copy).unwrap().status, TabStatus::Background);
        assert_eq!(m.active_id(), Some(b), "duplicate does not steal focus");
        assert_eq!(m.duplicate(999, 5), None);
    }

    #[test]
    fn reopen_closed_tab_is_lifo_and_restores_metadata() {
        let mut m = mgr(300, 4);
        let a = m.open("https://a.example/", "A", 0, true);
        let b = m.open("https://b.example/", "B", 0, false);
        let c = m.open("https://c.example/", "C", 0, true);
        m.set_pinned(b, true);
        m.set_audible(b, true);

        m.close(b, 10);
        m.close(a, 20);
        // Stack is oldest-first; peek shows the next reopen target.
        assert_eq!(m.closed_tab_count(), 2);
        assert_eq!(m.closed_tabs()[0].url, "https://b.example/");
        assert_eq!(m.closed_tabs()[0].index, 1);
        assert!(m.closed_tabs()[0].pinned);
        assert!(!m.closed_tabs()[0].was_active);
        assert_eq!(m.closed_tabs()[0].closed_at, 10);
        assert_eq!(m.peek_closed_tab().unwrap().url, "https://a.example/");
        assert!(!m.peek_closed_tab().unwrap().was_active);
        assert!(m.can_reopen_closed_tab());

        // Most recently closed (a) comes back first, at its old index,
        // active, with a fresh id; c drops to the background.
        let a2 = m.reopen_closed_tab(30).unwrap();
        assert_ne!(a2, a);
        assert_eq!(m.active_id(), Some(a2));
        assert_eq!(m.tabs()[0].id, a2);
        assert_eq!(m.get(c).unwrap().status, TabStatus::Background);
        assert_eq!(m.get(c).unwrap().last_active_at, 30);
        assert_eq!(m.closed_tab_count(), 1);

        // Then b, pinned restored, audible not inherited.
        let b2 = m.reopen_closed_tab(40).unwrap();
        assert_ne!(b2, b);
        assert_eq!(m.tabs()[1].id, b2);
        assert!(m.get(b2).unwrap().pinned);
        assert!(!m.get(b2).unwrap().audible);
        assert_eq!(m.get(b2).unwrap().title, "B");
        assert_eq!(m.active_id(), Some(b2));

        assert!(!m.can_reopen_closed_tab());
        assert_eq!(m.peek_closed_tab(), None);
        assert_eq!(m.reopen_closed_tab(50), None);
    }

    #[test]
    fn reopen_into_empty_manager_and_was_active_metadata() {
        let mut m = mgr(300, 4);
        let a = m.open("shadow://home", "Tab mới", 0, true);
        assert_eq!(m.close(a, 5), None);
        assert!(m.is_empty());
        assert!(m.peek_closed_tab().unwrap().was_active);
        let reopened = m.reopen_closed_tab(6).unwrap();
        assert_eq!(m.active_id(), Some(reopened));
        assert_eq!(m.get(reopened).unwrap().status, TabStatus::Active);
        // Closing an unknown / already-closed id records nothing.
        m.close(999, 7);
        m.close(a, 7);
        assert_eq!(m.closed_tab_count(), 0);
    }

    #[test]
    fn closed_stack_limit_drops_oldest_and_zero_disables() {
        let mut m = mgr(300, 4);
        assert_eq!(m.max_closed_tabs(), DEFAULT_MAX_CLOSED_TABS);
        m.set_max_closed_tabs(3);
        let mut ids = Vec::new();
        for i in 0..5 {
            ids.push(m.open(format!("https://{i}.example/"), "T", i, false));
        }
        for (i, id) in ids.iter().enumerate() {
            m.close(*id, 100 + i as i64);
        }
        // Only the three most recent closes survive, oldest first.
        let urls: Vec<&str> = m.closed_tabs().iter().map(|t| t.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://2.example/",
                "https://3.example/",
                "https://4.example/"
            ]
        );
        // Shrinking the limit trims immediately; 0 disables remembering.
        m.set_max_closed_tabs(1);
        assert_eq!(m.closed_tab_count(), 1);
        assert_eq!(m.peek_closed_tab().unwrap().url, "https://4.example/");
        m.set_max_closed_tabs(0);
        assert_eq!(m.closed_tab_count(), 0);
        let x = m.open("https://x.example/", "X", 200, true);
        m.close(x, 201);
        assert_eq!(m.closed_tab_count(), 0);
        assert_eq!(m.reopen_closed_tab(202), None);
    }

    #[test]
    fn unsafe_urls_are_never_stored_for_reopen() {
        let mut m = mgr(300, 4);
        for url in [
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "data:text/html,hi",
            "blob:https://a.example/id",
            "chrome://settings",
            "view-source:https://a.example/",
            "https://",
            "https://exa mple.example/",
            "java\tscript:alert(1)",
            "",
            "   ",
        ] {
            let id = m.open(url, "x", 0, false);
            m.close(id, 1);
            assert_eq!(m.closed_tab_count(), 0, "{url:?} must not be stored");
            assert!(!m.push_closed_tab(ClosedTab {
                url: url.into(),
                title: "x".into(),
                pinned: false,
                index: 0,
                was_active: false,
                closed_at: 1,
            }));
        }
        // Safe schemes are stored, URL trimmed.
        for url in [
            "https://ok.example/",
            "http://ok.example/",
            "file:///tmp/a.html",
            "shadow://home",
            "about:blank",
            "  https://trim.example/  ",
        ] {
            let id = m.open(url, "ok", 0, false);
            m.close(id, 2);
        }
        assert_eq!(m.closed_tab_count(), 6);
        assert_eq!(m.peek_closed_tab().unwrap().url, "https://trim.example/");
        m.clear_closed_tabs();
        assert_eq!(m.closed_tab_count(), 0);
    }

    #[test]
    fn reopen_specific_entry_clamps_index() {
        let mut m = mgr(300, 4);
        let a = m.open("https://a.example/", "A", 0, true);
        let b = m.open("https://b.example/", "B", 0, false);
        let c = m.open("https://c.example/", "C", 0, false);
        let d = m.open("https://d.example/", "D", 0, false);
        m.close(d, 10); // index 3
        m.close(c, 11);
        m.close(b, 12);
        assert_eq!(m.len(), 1);
        // Out of range consumes nothing.
        assert_eq!(m.reopen_closed_tab_at(3, 13), None);
        assert_eq!(m.closed_tab_count(), 3);
        // Pick the oldest entry (d) directly; its index 3 clamps to the end.
        let d2 = m.reopen_closed_tab_at(2, 14).unwrap();
        assert_eq!(
            m.tabs().iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![a, d2]
        );
        assert_eq!(m.active_id(), Some(d2));
        // Remaining stack keeps its order: c is now the oldest.
        assert_eq!(m.closed_tabs()[0].url, "https://c.example/");
        assert_eq!(m.peek_closed_tab().unwrap().url, "https://b.example/");
    }

    #[test]
    fn tab_history_visit_back_forward_and_truncate() {
        let mut h = TabHistory::new();
        assert!(!h.can_back() && !h.can_forward());
        h.visit("https://a.example/", "A");
        h.visit("https://b.example/", "B");
        h.visit("https://c.example/", "C");
        assert!(h.can_back() && !h.can_forward());
        assert_eq!(h.back_target().unwrap().url, "https://b.example/");
        // Engine-internal back: visiting the previous URL moves the
        // index instead of pushing a duplicate.
        h.visit("https://b.example/", "B");
        assert_eq!(h.entries().len(), 3);
        assert!(h.can_back() && h.can_forward());
        assert_eq!(h.forward_target().unwrap().url, "https://c.example/");
        // Reload of the current URL only refreshes the title.
        h.visit("https://b.example/", "B mới");
        assert_eq!(h.entries().len(), 3);
        assert_eq!(h.current().unwrap().title, "B mới");
        // A fresh navigation from the middle truncates forward.
        h.visit("https://d.example/", "D");
        assert_eq!(h.entries().len(), 3);
        assert_eq!(h.current().unwrap().url, "https://d.example/");
        assert!(!h.can_forward());
        // Scroll rides on the current entry.
        h.set_current_scroll(0.0, 1234.0);
        assert_eq!(h.current().unwrap().scroll_y, 1234.0);
        h.visit("https://b.example/", "B");
        assert_eq!(h.current().unwrap().url, "https://b.example/");
        assert_eq!(h.forward_target().unwrap().scroll_y, 1234.0);
    }

    #[test]
    fn tab_history_from_parts_sanitises_and_caps() {
        let entries: Vec<HistoryEntry> = (0..80)
            .map(|i| HistoryEntry {
                url: format!("https://{i}.example/"),
                title: String::new(),
                scroll_x: 0.0,
                scroll_y: 0.0,
            })
            .chain(std::iter::once(HistoryEntry {
                url: "javascript:alert(1)".into(),
                ..Default::default()
            }))
            .collect();
        let h = TabHistory::from_parts(entries, 999);
        assert_eq!(h.entries().len(), MAX_TAB_HISTORY_ENTRIES);
        assert_eq!(h.index(), Some(MAX_TAB_HISTORY_ENTRIES - 1));
        assert!(h.entries().iter().all(|e| e.url.starts_with("https://")));
        let empty = TabHistory::from_parts(Vec::new(), 3);
        assert_eq!(empty.index(), None);
        assert!(!empty.can_back());
    }

    #[test]
    fn page_snapshot_parse_caps_and_scripts_exclude_passwords() {
        let raw = r#"{"url":"https://a.example/form","scroll_x":0,"scroll_y":640,
            "form":[{"key":"i:name","value":"Phi","checked":null},
                    {"key":"n:agree:0","value":"on","checked":true}],
            "cookies":"fixture=1; theme=dark"}"#;
        let snap = PageSnapshot::from_json_str(raw).unwrap();
        assert_eq!(snap.scroll_y, 640.0);
        assert_eq!(snap.form.len(), 2);
        assert_eq!(snap.form[1].checked, Some(true));
        assert!(PageSnapshot::from_json_str("not json").is_none());
        assert!(PageSnapshot::from_json_str(r#"{"url":""}"#).is_none());

        // Capture never reads password/file fields; restore never
        // writes them either, even if a snapshot somehow carried one.
        let capture = PageSnapshot::capture_script();
        assert!(capture.contains("password:1"), "capture skips passwords");
        assert!(capture.contains("file:1"), "capture skips file inputs");
        let restore = snap.restore_script(true);
        assert!(restore.contains("type==='password'"));
        assert!(
            !restore.contains("fixture=1"),
            "snapshot cookies are never injected (Google CookieMismatch)"
        );
        assert!(capture.contains("cookies:''"), "capture never reads document.cookie");
        assert!(restore.contains("window.scrollTo"));
        let no_cookies = snap.restore_script(false);
        assert!(
            !no_cookies.contains("fixture=1"),
            "cookie injection stays off"
        );
        // Hostile form values stay inside the JSON payload.
        let evil = PageSnapshot {
            url: "https://a.example/".into(),
            form: vec![FormFieldState {
                key: "i:x".into(),
                value: "\";alert(1);//".into(),
                checked: None,
            }],
            ..Default::default()
        };
        let script = evil.restore_script(false);
        assert!(
            script.contains(r#"\";alert(1);//"#),
            "value is JSON-escaped"
        );
    }
}
