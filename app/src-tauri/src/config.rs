//! User configuration for the GUI: themes (TOML files) and settings
//! (`settings.toml`), both in hex's config folder next to `spells.toml`.
//! The folder is watched so saving a theme or settings applies at once.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use tauri::{AppHandle, Emitter};

type CmdResult<T> = Result<T, String>;

/// Emitted (no payload) when anything in the config folder changes.
pub const CONFIG_EVENT: &str = "hex://config-changed";

const BUILTIN: &[(&str, &str)] = &[
    ("graphite", include_str!("../themes/graphite.toml")),
    ("ember", include_str!("../themes/ember.toml")),
    ("tide", include_str!("../themes/tide.toml")),
    ("daylight", include_str!("../themes/daylight.toml")),
    ("violet", include_str!("../themes/violet.toml")),
];

/// Theme file keys → the CSS custom properties they set.
const UI_KEYS: &[(&str, &str)] = &[
    ("window", "win"),
    ("panel", "panel"),
    ("raised", "raised"),
    ("line", "line"),
    ("terminal", "term"),
    ("text", "fg"),
    ("muted", "muted"),
    ("faint", "faint"),
    ("accent", "accent"),
    ("accent_text", "accent-ink"),
    ("selection", "select-solid"),
];
const STATE_KEYS: &[(&str, &str)] = &[
    ("working", "working"),
    ("attention", "attention"),
    ("attention_text", "attention-ink"),
    ("idle", "idle"),
    ("cache_fresh", "cache-fresh"),
    ("cache_late", "cache-late"),
];

pub fn config_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("hex"))
}
fn themes_dir() -> Option<PathBuf> {
    config_dir().map(|d| d.join("themes"))
}
fn layouts_dir() -> Option<PathBuf> {
    config_dir().map(|d| d.join("layouts"))
}

/* ---------- project layouts ---------- */

/// Grid shapes a layout file can ask for, and how many panes each holds.
const SHAPES: &[(&str, usize)] = &[
    ("single", 1),
    ("columns", 2),
    ("main-stack", 3),
    ("grid-2x2", 4),
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutToml {
    name: Option<String>,
    project: String,
    shape: Option<String>,
    #[serde(default, rename = "pane")]
    panes: Vec<PaneToml>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PaneToml {
    spell: Option<String>,
    branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProjectLayout {
    pub id: String,
    pub name: String,
    pub project: PathBuf,
    /// One of SHAPES.
    pub shape: String,
    pub panes: Vec<LayoutPane>,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct LayoutPane {
    pub spell: String,
    /// None: the main clone. "ask": ask for a new branch on open. Else that
    /// branch's worktree (created if needed).
    pub branch: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LayoutList {
    pub layouts: Vec<ProjectLayout>,
    pub problems: Vec<String>,
    pub dir: Option<PathBuf>,
}

fn expand_home(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(h)) => h.join(rest),
        _ if path == "~" => home.map(Path::to_path_buf).unwrap_or_else(|| path.into()),
        _ => PathBuf::from(path),
    }
}

fn parse_layout(
    id: &str,
    path: &Path,
    text: &str,
    home: Option<&Path>,
    problems: &mut Vec<String>,
) -> Option<ProjectLayout> {
    let file: LayoutToml = match toml::from_str(text) {
        Ok(f) => f,
        Err(e) => {
            problems.push(format!("layouts/{id}.toml: {e}"));
            return None;
        }
    };
    let project = expand_home(&file.project, home);
    if !project.is_dir() {
        problems.push(format!(
            "layouts/{id}.toml: project folder {} doesn't exist",
            project.display()
        ));
        return None;
    }
    if file.panes.is_empty() {
        problems.push(format!("layouts/{id}.toml: add at least one [[pane]]"));
        return None;
    }
    let shape = match file.shape.as_deref() {
        Some(s) => match SHAPES.iter().find(|(name, _)| *name == s) {
            Some((name, _)) => (*name).to_owned(),
            None => {
                let names: Vec<_> = SHAPES.iter().map(|(n, _)| *n).collect();
                problems.push(format!(
                    "layouts/{id}.toml: shape \"{s}\" should be one of {}",
                    names.join(", ")
                ));
                return None;
            }
        },
        None => match SHAPES.iter().find(|(_, n)| *n >= file.panes.len()) {
            Some((name, _)) => (*name).to_owned(),
            None => "grid-2x2".to_owned(),
        },
    };
    let slots = SHAPES
        .iter()
        .find(|(n, _)| *n == shape)
        .map_or(4, |(_, n)| *n);
    if file.panes.len() > slots {
        problems.push(format!(
            "layouts/{id}.toml: {shape} holds {slots} panes; the other {} are left out",
            file.panes.len() - slots
        ));
    }
    let panes = file
        .panes
        .into_iter()
        .take(slots)
        .map(|p| LayoutPane {
            // Empty: the default agent tool.
            spell: p.spell.unwrap_or_default(),
            branch: p.branch.filter(|b| !b.trim().is_empty()),
        })
        .collect();
    Some(ProjectLayout {
        id: id.to_owned(),
        name: file.name.unwrap_or_else(|| id.to_owned()),
        project,
        shape,
        panes,
        path: path.to_path_buf(),
    })
}

pub fn load_layouts(dir: Option<&Path>, home: Option<&Path>) -> LayoutList {
    let mut layouts = Vec::new();
    let mut problems = Vec::new();
    if let Some(dir) = dir
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        let mut files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        files.sort();
        for path in files {
            let id = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            match std::fs::read_to_string(&path) {
                Ok(text) => layouts.extend(parse_layout(&id, &path, &text, home, &mut problems)),
                Err(e) => problems.push(format!("layouts/{id}.toml: {e}")),
            }
        }
    }
    LayoutList {
        layouts,
        problems,
        dir: dir.map(Path::to_path_buf),
    }
}

#[tauri::command]
pub fn list_layouts() -> LayoutList {
    load_layouts(layouts_dir().as_deref(), dirs::home_dir().as_deref())
}

const LAYOUT_TEMPLATE: &str = r#"# A hex project layout: opens a tab with these sessions. Pick it from the
# "+" menu in the tab bar.
name    = "My layout"
project = "~/path/to/your/repo"   # the main clone
shape   = "main-stack"            # single | columns | main-stack | grid-2x2
                                  # (leave out to fit the number of panes)

[[pane]]              # panes fill the shape in order
spell  = "claude"
branch = "ask"        # ask for a new worktree branch when opening

[[pane]]
spell  = "claude"
branch = "main"       # a branch's worktree (created if needed)

[[pane]]
spell = "shell"       # no branch: the main clone
"#;

/// Write a commented template to the layouts folder; returns its path.
#[tauri::command]
pub fn new_layout_file() -> CmdResult<PathBuf> {
    let dir = layouts_dir().ok_or("no config folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut n = 1;
    let path = loop {
        let candidate = dir.join(if n == 1 {
            "my-layout.toml".to_owned()
        } else {
            format!("my-layout-{n}.toml")
        });
        if !candidate.exists() {
            break candidate;
        }
        n += 1;
    };
    std::fs::write(&path, LAYOUT_TEMPLATE).map_err(|e| e.to_string())?;
    Ok(path)
}

/* ---------- themes ---------- */

#[derive(Debug, Default, Deserialize)]
struct ThemeFile {
    name: Option<String>,
    kind: Option<String>,
    #[serde(default)]
    ui: BTreeMap<String, String>,
    #[serde(default)]
    state: BTreeMap<String, String>,
    #[serde(default)]
    terminal: TerminalFile,
}

#[derive(Debug, Default, Deserialize)]
struct TerminalFile {
    foreground: Option<String>,
    background: Option<String>,
    cursor: Option<String>,
    selection: Option<String>,
    #[serde(default)]
    palette: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Theme {
    /// File stem; what settings.toml refers to.
    pub id: String,
    pub name: String,
    /// "dark" or "light".
    pub kind: String,
    pub builtin: bool,
    pub path: Option<PathBuf>,
    /// CSS custom property (without `--`) → colour.
    pub colors: BTreeMap<String, String>,
    pub terminal: TerminalColors,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct TerminalColors {
    pub foreground: Option<String>,
    pub background: Option<String>,
    pub cursor: Option<String>,
    pub selection: Option<String>,
    /// Empty, or exactly 16 colours.
    pub palette: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ThemeList {
    pub themes: Vec<Theme>,
    /// Human-readable problems with user theme files.
    pub problems: Vec<String>,
    pub dir: Option<PathBuf>,
}

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`. Nothing else reaches CSS.
fn is_color(s: &str) -> bool {
    let Some(hex) = s.strip_prefix('#') else {
        return false;
    };
    matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Build a theme from a file on top of `base` (the built-in of the same kind).
fn build(
    id: &str,
    text: &str,
    base: Option<&Theme>,
    problems: &mut Vec<String>,
) -> Result<Theme, String> {
    let file: ThemeFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let kind = match file.kind.as_deref() {
        Some("light") => "light",
        Some("dark") | None => "dark",
        Some(other) => {
            problems.push(format!("{id}: kind \"{other}\" should be dark or light"));
            "dark"
        }
    };
    let mut colors = base.map(|b| b.colors.clone()).unwrap_or_default();
    for (section, table, keys) in [
        ("ui", &file.ui, UI_KEYS),
        ("state", &file.state, STATE_KEYS),
    ] {
        for (key, value) in table {
            match keys.iter().find(|(k, _)| k == key) {
                Some((_, var)) if is_color(value) => {
                    colors.insert((*var).to_owned(), value.clone());
                }
                Some(_) => problems.push(format!(
                    "{id}: [{section}] {key} = \"{value}\" isn't a hex colour"
                )),
                None => problems.push(format!("{id}: [{section}] has no setting called {key}")),
            }
        }
    }
    let mut checked = |field: &str, v: Option<String>| match v {
        Some(c) if is_color(&c) => Some(c),
        Some(c) => {
            problems.push(format!(
                "{id}: [terminal] {field} = \"{c}\" isn't a hex colour"
            ));
            None
        }
        None => None,
    };
    let base_term = base.map(|b| b.terminal.clone()).unwrap_or_default();
    let mut terminal = TerminalColors {
        foreground: checked("foreground", file.terminal.foreground).or(base_term.foreground),
        background: checked("background", file.terminal.background).or(base_term.background),
        cursor: checked("cursor", file.terminal.cursor).or(base_term.cursor),
        selection: checked("selection", file.terminal.selection).or(base_term.selection),
        palette: base_term.palette,
    };
    let palette = file.terminal.palette;
    if !palette.is_empty() {
        if palette.len() == 16 && palette.iter().all(|c| is_color(c)) {
            terminal.palette = palette;
        } else {
            problems.push(format!("{id}: [terminal] palette needs 16 hex colours"));
        }
    }
    Ok(Theme {
        id: id.to_owned(),
        name: file.name.unwrap_or_else(|| id.to_owned()),
        kind: kind.to_owned(),
        builtin: false,
        path: None,
        colors,
        terminal,
    })
}

fn builtins() -> Vec<Theme> {
    let mut out: Vec<Theme> = Vec::new();
    for (id, text) in BUILTIN {
        let mut ignored = Vec::new();
        let mut t = build(id, text, None, &mut ignored).expect("built-in themes parse");
        t.builtin = true;
        out.push(t);
    }
    out
}

/// Built-in themes plus the user's (which win on the same id).
pub fn load_themes(dir: Option<&Path>) -> ThemeList {
    let originals = builtins();
    let mut themes = originals.clone();
    let mut problems = Vec::new();
    // User themes always layer on the built-ins, even if a user file replaces one.
    let base_of = |kind: &str| {
        let id = if kind == "light" {
            "daylight"
        } else {
            "graphite"
        };
        originals.iter().find(|t| t.id == id).cloned()
    };
    if let Some(dir) = dir
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        let mut files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "toml"))
            .collect();
        files.sort();
        for path in files {
            let id = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) => {
                    problems.push(format!("{id}: {e}"));
                    continue;
                }
            };
            // Peek at `kind` to pick the base, then build on it.
            let kind = toml::from_str::<ThemeFile>(&text)
                .ok()
                .and_then(|f| f.kind)
                .unwrap_or_else(|| "dark".into());
            let base = base_of(&kind);
            match build(&id, &text, base.as_ref(), &mut problems) {
                Ok(mut t) => {
                    t.path = Some(path);
                    themes.retain(|x| x.id != t.id);
                    themes.push(t);
                }
                Err(e) => problems.push(format!("{id}: {e}")),
            }
        }
    }
    ThemeList {
        themes,
        problems,
        dir: dir.map(Path::to_path_buf),
    }
}

#[tauri::command]
pub fn list_themes() -> ThemeList {
    load_themes(themes_dir().as_deref())
}

/// Copy a theme into the user's themes folder to edit; returns the file.
/// A user theme is already editable, so that just returns its path.
#[tauri::command]
pub fn customise_theme(id: String) -> CmdResult<PathBuf> {
    let dir = themes_dir().ok_or("no config folder")?;
    let list = load_themes(Some(&dir));
    let theme = list
        .themes
        .iter()
        .find(|t| t.id == id)
        .ok_or(format!("no theme {id}"))?;
    if let Some(path) = &theme.path {
        return Ok(path.clone());
    }
    let (_, text) = BUILTIN
        .iter()
        .find(|(b, _)| *b == id)
        .ok_or(format!("no built-in theme {id}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut n = 1;
    let path = loop {
        let candidate = dir.join(if n == 1 {
            format!("{id}-custom.toml")
        } else {
            format!("{id}-custom-{n}.toml")
        });
        if !candidate.exists() {
            break candidate;
        }
        n += 1;
    };
    let renamed = text.replacen(
        &format!("name = \"{}\"", theme.name),
        &format!("name = \"{} (custom)\"", theme.name),
        1,
    );
    std::fs::write(&path, renamed).map_err(|e| e.to_string())?;
    Ok(path)
}

/// The themes folder, created if needed (for "Open themes folder").
#[tauri::command]
pub fn ensure_themes_dir() -> CmdResult<PathBuf> {
    let dir = themes_dir().ok_or("no config folder")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/* ---------- settings ---------- */

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    /// The agent tool to use when none is named ("claude", "codex"); empty
    /// for the first one installed. hexd reads this.
    pub default_tool: String,
    /// Action → key combos, only where they differ from the defaults.
    pub keys: BTreeMap<String, Vec<String>>,
    pub gestures: Gestures,
    pub links: Links,
    pub usage: UsageSettings,
    pub assistant: AssistantSettings,
    pub planning: PlanningSettings,
    pub build: BuildSettings,
    pub routing: RoutingSettings,
    pub sandbox: SandboxSettings,
}

/// Docker sandboxes. hexd reads this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxSettings {
    /// The size a cloud session starts at when the spell names none:
    /// micro, small, medium, large or xl.
    pub cloud_size: String,
    /// Minutes a cloud session sits idle before hex pauses it (stops its
    /// sandbox until a key is typed); 0 never.
    pub cloud_idle_minutes: u32,
    /// The org's sandbox kit, beneath every project's (docs/KITS.md).
    #[serde(skip_serializing_if = "OrgKitSettings::is_empty")]
    pub org_kit: OrgKitSettings,
    /// The developer's own kits (folders on this machine), between the
    /// org's and the project's, for the folders each names.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kits: Vec<OwnKitSettings>,
}

/// One of the developer's own sandbox kits. hexd reads this.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnKitSettings {
    /// The kit's folder.
    pub path: String,
    /// Where it's used (a project inside one of these); none: everywhere.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
}

/// The org's signed sandbox kit. hexd reads this.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrgKitSettings {
    /// Pinned by digest: `registry/repo@sha256:…`.
    #[serde(rename = "ref", skip_serializing_if = "String::is_empty")]
    pub reference: String,
    /// A PEM public key file, for key-based signatures...
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key: String,
    /// ...or the keyless signer's identity and OIDC issuer.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub identity: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub issuer: String,
    /// By project (the worktree's top): "off", or another reference.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub projects: std::collections::BTreeMap<String, String>,
}

impl OrgKitSettings {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for SandboxSettings {
    fn default() -> Self {
        Self {
            cloud_size: "small".into(),
            cloud_idle_minutes: 5,
            org_kit: OrgKitSettings::default(),
            kits: Vec::new(),
        }
    }
}

/// Which tool new work starts on, by order and plan limits. hexd reads
/// this (see docs/ROUTING.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingSettings {
    /// Tool ids, most preferred first. Empty: `default_tool`, then the rest.
    pub order: Vec<String>,
    /// Near a limit: "ask" (a choice on the card), "auto" or "never".
    pub fallback: String,
    /// Percent used at which a tool counts as near its limit, per window.
    pub switch_at: BTreeMap<String, u8>,
    /// hex's own agents switch this much earlier.
    pub reserve: u8,
    /// Per-tool overrides (`[routing.tools.codex.switch_at]`).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, ToolRouting>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolRouting {
    pub switch_at: BTreeMap<String, u8>,
}

impl Default for RoutingSettings {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            fallback: "ask".into(),
            switch_at: [("5h".to_owned(), 90), ("week".to_owned(), 90)].into(),
            reserve: 15,
            tools: BTreeMap::new(),
        }
    }
}

/// After a build. hexd reads this.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildSettings {
    pub verify: Verify,
}

/// The verifier agent checks a finished build against its plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Verify {
    /// "always", "ask" or "never".
    pub when: String,
    /// Findings sent straight to the builder to fix, by tag: "blocker",
    /// "suggestion", "nitpick".
    pub fix: Vec<String>,
}

impl Default for Verify {
    fn default() -> Self {
        Self {
            when: "ask".into(),
            fix: vec!["blocker".into(), "suggestion".into()],
        }
    }
}

/// Planning teams. hexd reads this.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanningSettings {
    pub second_pass: SecondPass,
}

/// A second model from another provider looks at a team's plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecondPass {
    /// "always", "ask" or "never".
    pub when: String,
    /// "review" (critique the plan) or "independent" (plan separately).
    /// Who runs it is the `second-opinion` agent (agents.toml).
    pub mode: String,
}

impl Default for SecondPass {
    fn default() -> Self {
        Self {
            when: "ask".into(),
            mode: "review".into(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "graphite".into(),
            default_tool: String::new(),
            keys: BTreeMap::new(),
            gestures: Gestures::default(),
            links: Links::default(),
            usage: UsageSettings::default(),
            assistant: AssistantSettings::default(),
            planning: PlanningSettings::default(),
            build: BuildSettings::default(),
            routing: RoutingSettings::default(),
            sandbox: SandboxSettings::default(),
        }
    }
}

/// Who answers the assistant's questions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// The Claude API.
    Anthropic,
    /// Anything that speaks OpenAI's chat completions: OpenAI, or a local
    /// server such as Ollama, LM Studio, llama.cpp or vLLM.
    Openai,
    /// An agent tool on this computer (Claude Code, Codex), run by hexd
    /// with the user's own login (no API key; counts toward its plan).
    /// `claude_code`, the old name, still reads.
    #[default]
    #[serde(alias = "claude_code")]
    Agent,
}

/// The assistant's model. Its API key lives in the system keychain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AssistantSettings {
    pub provider: Provider,
    /// For `agent`: which tool ("claude", "codex"); empty for the default.
    pub tool: String,
    /// Empty, for `agent`: the tool's own pick for the assistant.
    pub model: String,
    /// The server; empty for the provider's own.
    pub base_url: String,
    /// The user has been told what the assistant reads and sends.
    pub acknowledged: bool,
    /// Whether the assistant's actions wait for approval: "always" or
    /// "never". hexd reads this.
    pub confirm: String,
    /// Where new projects go; empty for `~/hex/work`. hexd reads this.
    pub work_folder: String,
    /// How to start new work: the assistant picks the first rule that fits.
    pub routes: Vec<Route>,
}

/// A routing rule: for work like `when`, start `spell` (as `team`, on
/// `model`). Empty fields are left to the defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Route {
    pub when: String,
    /// Empty for the default agent tool.
    pub spell: String,
    pub team: String,
    /// One of hex's agents (instead of a team): it picks the model and
    /// effort for whichever tool runs it.
    pub agent: String,
    pub model: String,
}

impl Route {
    fn new(when: &str, team: &str, agent: &str) -> Self {
        Self {
            when: when.into(),
            team: team.into(),
            agent: agent.into(),
            ..Self::default()
        }
    }
}

pub fn default_routes() -> Vec<Route> {
    vec![
        Route::new(
            "Planning: a new project, a large feature, or anything with open design questions",
            "plan",
            "",
        ),
        Route::new(
            "Building something planned or sizeable (several steps or files)",
            "build",
            "",
        ),
        // The builder agent: Sonnet on Claude Code, its own pick on others.
        Route::new("A small, specific change or fix", "", "builder"),
    ]
}

impl Default for AssistantSettings {
    fn default() -> Self {
        Self {
            provider: Provider::Agent,
            tool: String::new(),
            model: String::new(),
            base_url: String::new(),
            acknowledged: false,
            confirm: "always".into(),
            work_folder: String::new(),
            routes: default_routes(),
        }
    }
}

/// What the sidebar's usage line adds up across sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UsageFooter {
    /// Token totals (suits subscription plans).
    #[default]
    Tokens,
    /// Cost at API prices (suits API keys).
    Cost,
    Off,
}

/// Dollars per million tokens. Cache prices default from `input` when left out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write_5m: Option<f64>,
    pub cache_write_1h: Option<f64>,
}

/// Token and cost display. The model tables add to (and override) hex's
/// built-in ones, matched by model id prefix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageSettings {
    pub footer: UsageFooter,
    /// Show each tool's plan limits (5 hour, weekly) in the sidebar.
    pub limits: bool,
    /// Context window per model, in tokens.
    pub context_windows: BTreeMap<String, u64>,
    pub prices: BTreeMap<String, Price>,
}

impl Default for UsageSettings {
    fn default() -> Self {
        Self {
            footer: UsageFooter::default(),
            limits: true,
            context_windows: BTreeMap::new(),
            prices: BTreeMap::new(),
        }
    }
}

/// What a swipe steps through. "Next" is down the sidebar or right along the tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Nav {
    Sessions,
    Tabs,
    Projects,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Modifier {
    Alt,
    Ctrl,
}

/// Trackpad swipes. Each gesture picks a [`Nav`]; ids listed in `reverse`
/// run the other way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gestures {
    /// Two fingers sideways over the grid.
    pub grid: Nav,
    /// Two fingers sideways over the tab bar.
    pub tab_bar: Nav,
    /// Two fingers up/down anywhere while `modifier` is held (without it they
    /// scroll the terminal).
    pub vertical: Nav,
    pub modifier: Modifier,
    /// Three fingers sideways / up-down. Linux only; elsewhere the system keeps them.
    pub three_sideways: Nav,
    pub three_vertical: Nav,
    /// Gesture ids (`grid`, `tab_bar`, ...) whose direction is flipped.
    pub reverse: Vec<String>,
    /// Pixels of travel before a two-finger swipe fires.
    pub swipe_distance: u32,

    // Earlier on/off switches, read once and folded into the fields above.
    #[serde(skip_serializing)]
    swipe_sessions: Option<bool>,
    #[serde(skip_serializing)]
    swipe_tabs: Option<bool>,
    #[serde(skip_serializing)]
    swipe_projects: Option<bool>,
}

impl Default for Gestures {
    fn default() -> Self {
        Self {
            grid: Nav::Sessions,
            tab_bar: Nav::Tabs,
            vertical: Nav::Projects,
            modifier: Modifier::Alt,
            three_sideways: Nav::Tabs,
            three_vertical: Nav::Off,
            reverse: Vec::new(),
            swipe_distance: 140,
            swipe_sessions: None,
            swipe_tabs: None,
            swipe_projects: None,
        }
    }
}

impl Gestures {
    /// Turn off what an older settings file switched off.
    fn migrate(&mut self) {
        if self.swipe_sessions.take() == Some(false) {
            self.grid = Nav::Off;
        }
        if self.swipe_tabs.take() == Some(false) {
            self.tab_bar = Nav::Off;
            self.three_sideways = Nav::Off;
        }
        if self.swipe_projects.take() == Some(false) {
            self.vertical = Nav::Off;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Links {
    /// Ctrl/Cmd must be held to open a link (otherwise a plain click opens it).
    pub require_modifier: bool,
}

impl Default for Links {
    fn default() -> Self {
        Self {
            require_modifier: true,
        }
    }
}

fn settings_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("settings.toml"))
}

/// Settings plus any problem reading them (defaults are used then).
#[derive(Debug, Serialize)]
pub struct LoadedSettings {
    pub settings: Settings,
    pub problem: Option<String>,
    pub path: Option<PathBuf>,
}

pub fn read_settings(path: Option<&Path>) -> LoadedSettings {
    let (settings, problem) = match path.map(std::fs::read_to_string) {
        Some(Ok(text)) => match toml::from_str::<Settings>(&text) {
            Ok(mut s) => {
                s.gestures.migrate();
                (s, None)
            }
            Err(e) => (Settings::default(), Some(format!("settings.toml: {e}"))),
        },
        _ => (Settings::default(), None),
    };
    LoadedSettings {
        settings,
        problem,
        path: path.map(Path::to_path_buf),
    }
}

#[tauri::command]
pub fn get_settings() -> LoadedSettings {
    read_settings(settings_path().as_deref())
}

#[tauri::command]
pub fn set_settings(settings: Settings) -> CmdResult<()> {
    let path = settings_path().ok_or("no config folder")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = toml::to_string_pretty(&settings).map_err(|e| e.to_string())?;
    let text = format!("# hex settings. Edit here or in the app (Ctrl+,).\n\n{body}");
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/* ---------- watching ---------- */

/// Emit CONFIG_EVENT whenever the config folder or themes change. The
/// watcher lives for the whole app, so it's leaked on purpose.
pub fn watch(app: AppHandle) {
    use notify::{RecursiveMode, Watcher};
    let Some(dir) = config_dir() else { return };
    let _ = std::fs::create_dir_all(dir.join("themes"));
    let mut watcher =
        match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if res.is_ok_and(|e| !e.kind.is_access()) {
                let _ = app.emit(CONFIG_EVENT, ());
            }
        }) {
            Ok(w) => w,
            Err(e) => {
                eprintln!("hex: not watching config: {e}");
                return;
            }
        };
    if let Err(e) = watcher.watch(&dir, RecursiveMode::Recursive) {
        eprintln!("hex: not watching {}: {e}", dir.display());
        return;
    }
    Box::leak(Box::new(watcher));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_are_complete() {
        let list = load_themes(None);
        assert_eq!(list.themes.len(), BUILTIN.len());
        for t in &list.themes {
            assert_eq!(t.colors.len(), UI_KEYS.len() + STATE_KEYS.len(), "{}", t.id);
            assert_eq!(t.terminal.palette.len(), 16, "{}", t.id);
        }
        assert_eq!(
            list.themes
                .iter()
                .find(|t| t.id == "daylight")
                .unwrap()
                .kind,
            "light"
        );
    }

    #[test]
    fn user_themes_layer_on_the_base_and_report_problems() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mine.toml"),
            "name = \"Mine\"\n[ui]\naccent = \"#ff00aa\"\ntext = \"red; background: url(x)\"\nnope = \"#fff\"\n[terminal]\npalette = [\"#000\"]\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("graphite.toml"), "name = \"My Graphite\"\n").unwrap();
        std::fs::write(dir.path().join("broken.toml"), "name = ").unwrap();

        let list = load_themes(Some(dir.path()));
        let mine = list.themes.iter().find(|t| t.id == "mine").unwrap();
        assert_eq!(mine.colors["accent"], "#ff00aa");
        assert_eq!(mine.colors["fg"], "#e4e5e8"); // invalid value ignored, base kept
        assert_eq!(mine.terminal.palette.len(), 16); // bad palette ignored
        assert!(!mine.builtin);

        let g: Vec<_> = list.themes.iter().filter(|t| t.id == "graphite").collect();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].name, "My Graphite");

        let p = list.problems.join("\n");
        assert!(p.contains("isn't a hex colour"), "{p}");
        assert!(p.contains("no setting called nope"), "{p}");
        assert!(p.contains("palette needs 16"), "{p}");
        assert!(p.contains("broken"), "{p}");
    }

    #[test]
    fn layout_files_parse_and_explain_problems() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("proj")).unwrap();
        let dir = home.path().join("layouts");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("dev.toml"),
            "name = \"Dev\"\nproject = \"~/proj\"\n[[pane]]\nbranch = \"ask\"\n[[pane]]\nspell = \"shell\"\nbranch = \"\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("big.toml"),
            "project = \"~/proj\"\nshape = \"single\"\n[[pane]]\n[[pane]]\n",
        )
        .unwrap();
        std::fs::write(dir.join("gone.toml"), "project = \"~/nope\"\n[[pane]]\n").unwrap();
        std::fs::write(
            dir.join("odd.toml"),
            "project = \"~/proj\"\nshape = \"hexagon\"\n[[pane]]\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("typo.toml"),
            "project = \"~/proj\"\n[[pane]]\nspel = \"x\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("template.toml"),
            LAYOUT_TEMPLATE.replace("~/path/to/your/repo", "~/proj"),
        )
        .unwrap();

        let list = load_layouts(Some(&dir), Some(home.path()));
        let ids: Vec<_> = list.layouts.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["big", "dev", "template"]);

        let dev = &list.layouts[1];
        assert_eq!(dev.name, "Dev");
        assert_eq!(dev.project, home.path().join("proj"));
        assert_eq!(dev.shape, "columns"); // fitted to two panes
        assert_eq!(
            dev.panes[0],
            LayoutPane {
                spell: String::new(),
                branch: Some("ask".into())
            }
        );
        assert_eq!(dev.panes[1].branch, None);
        assert_eq!(list.layouts[0].panes.len(), 1);
        assert_eq!(list.layouts[2].panes.len(), 3);

        let p = list.problems.join("\n");
        for needle in ["left out", "doesn't exist", "hexagon", "spel"] {
            assert!(p.contains(needle), "missing {needle:?} in {p}");
        }
    }

    #[test]
    fn usage_tables_parse() {
        let s: Settings = toml::from_str(
            "[usage]\nfooter = \"cost\"\n[usage.context_windows]\n\"claude-haiku-5-5\" = 200000\n[usage.prices.\"my-local\"]\ninput = 0.0\noutput = 0.0\n",
        )
        .unwrap();
        assert_eq!(s.usage.footer, UsageFooter::Cost);
        assert_eq!(s.usage.context_windows["claude-haiku-5-5"], 200_000);
        assert_eq!(s.usage.prices["my-local"].cache_read, None);
        // And it survives a save.
        let back: Settings = toml::from_str(&toml::to_string_pretty(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn the_old_claude_code_provider_still_reads() {
        let s: Settings =
            toml::from_str("[assistant]\nprovider = \"claude_code\"\nmodel = \"haiku\"\n").unwrap();
        assert_eq!(s.assistant.provider, Provider::Agent);
        assert_eq!(s.assistant.tool, "");
        assert_eq!(s.assistant.model, "haiku");
    }

    #[test]
    fn settings_round_trip_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        std::fs::write(
            &path,
            "theme = \"tide\"\n[gestures]\nswipe_tabs = false\n[keys]\nnext_tab = [\"Alt+L\"]\n",
        )
        .unwrap();
        let s = read_settings(Some(&path)).settings;
        assert_eq!(s.theme, "tide");
        // An older file's `swipe_tabs = false` turns both tab gestures off.
        assert_eq!(s.gestures.tab_bar, Nav::Off);
        assert_eq!(s.gestures.three_sideways, Nav::Off);
        assert_eq!(s.gestures.grid, Nav::Sessions);
        assert_eq!(s.gestures.swipe_distance, 140);
        assert!(!toml::to_string(&s).unwrap().contains("swipe_tabs"));
        assert_eq!(s.keys["next_tab"], ["Alt+L"]);
        assert_eq!(s.usage.footer, UsageFooter::Tokens);
        assert!(s.links.require_modifier);

        std::fs::write(&path, "theme = 3").unwrap();
        let bad = read_settings(Some(&path));
        assert_eq!(bad.settings, Settings::default());
        assert!(bad.problem.is_some());
    }
}

/* ---------- sandbox notes ---------- */

/// What every sandboxed agent is told: hex's own notes, and the
/// developer's `sandbox.md` added after them (hexd reads the same file).
#[derive(Debug, Clone, Serialize)]
pub struct SandboxNotes {
    pub path: PathBuf,
    pub text: String,
    pub builtin: &'static str,
}

fn sandbox_notes_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("sandbox.md"))
}

#[tauri::command]
pub fn sandbox_notes() -> CmdResult<SandboxNotes> {
    let path = sandbox_notes_path().ok_or("no config folder")?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    Ok(SandboxNotes {
        path,
        text,
        builtin: hex_protocol::SANDBOX_NOTES,
    })
}

/// Save the developer's own sandbox notes (empty: none).
#[tauri::command]
pub fn save_sandbox_notes(text: String) -> CmdResult<()> {
    let path = sandbox_notes_path().ok_or("no config folder")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let text = text.trim();
    let body = if text.is_empty() {
        String::new()
    } else {
        format!("{text}\n")
    };
    std::fs::write(&path, body).map_err(|e| e.to_string())
}

#[cfg(test)]
mod registry {
    /// The app's settings registry (settingsSchema.ts) names real keys, and
    /// its defaults are the Rust ones, so "Changed from default" is right.
    #[test]
    fn the_settings_registry_matches_the_defaults() {
        let src = include_str!("../../src/settingsSchema.ts");
        let defaults = serde_json::to_value(super::Settings::default()).unwrap();
        let mut seen = 0;
        let mut key = None;
        for line in src.lines().map(str::trim) {
            if let Some(k) = line
                .strip_prefix("key: \"")
                .and_then(|l| l.strip_suffix("\","))
            {
                key = Some(k.to_owned());
            } else if let (Some(k), Some(d)) = (&key, line.strip_prefix("default: ")) {
                let want: serde_json::Value =
                    serde_json::from_str(d.trim_end_matches(',')).unwrap();
                let got = k.split('.').fold(&defaults, |v, part| &v[part]);
                // Left out of the file while empty (skip_serializing_if).
                let empty = got.is_null() && want == serde_json::json!("");
                assert!(
                    empty || got == &want,
                    "{k}: the registry's default {want} isn't the Rust one, {got}"
                );
                seen += 1;
                key = None;
            }
        }
        assert!(seen >= 10, "read {seen} settings from the registry");
    }
}
