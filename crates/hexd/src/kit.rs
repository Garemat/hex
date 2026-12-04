//! A project's sandbox kit (docs/KITS.md): the tools its sandboxes need,
//! as an sbx kit mixin committed at `.hex/sandbox/` in the worktree, built
//! once (in sbx's builder sandbox) and layered over the agent's kit.
//!
//! hex reads it before sbx does: a bounded copy is staged (no links or
//! special files), hashed, and its descriptor checked against what hex
//! supports, so the developer approves exactly the files that get built.
//! The same folder works with plain `sbx create <agent> --kit
//! ./.hex/sandbox/`.
//!
//! A developer's own kits (`[[sandbox.kits]]` in settings) are folders
//! on this machine, checked and approved the same way, for the folders
//! they name: a place to try a kit out before it goes to a project or
//! the org.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

/// Where a project keeps its kit, from the worktree's top.
pub const DIR: &str = ".hex/sandbox";
const MAX_FILES: usize = 64;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// The most of a kit's guidance hex passes on to the agent.
const MAX_GUIDANCE: usize = 2000;

/// Descriptor fields hex understands; anything else is refused.
const FIELDS: &[&str] = &[
    "schemaVersion",
    "displayName",
    "description",
    "sourceUrl",
    "licenses",
    "kind",
    "version",
    "args",
    "provides",
    "requires",
    "capabilities",
    "dockerfile",
    "build",
];
const NETWORK: &str = "com.docker.sandbox/network-policy@1";
const LIFECYCLE: &str = "com.docker.sandbox/lifecycle@1";
/// What a kit's commands may ask sbx to pass them: the sandbox's own
/// facts, nothing from this machine.
const HOOK_ENV: &[&str] = &["WORKSPACE_DIR", "SANDBOX_NAME", "SANDBOX_ID", "IS_SANDBOX"];
const CONTEXT: &[&str] = &[
    "com.docker.sandbox/agent-context@1",
    "com.docker.sandbox/agent-context@2",
];

/// When a kit's command runs, inside the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// Once, when the sandbox is made, before the agent starts.
    Install,
    /// Each time the sandbox starts.
    Startup,
}

/// One of a kit's commands (`lifecycle@1`), as the card shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    pub when: When,
    pub command: String,
    /// Who it runs as, when the kit says.
    pub user: Option<String>,
}

/// A project's kit (or one of the developer's own), staged and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kit {
    /// Its folder (in the project, or the developer's own).
    pub source: PathBuf,
    /// One of the developer's own kits, not the project's.
    pub personal: bool,
    /// hex's copy, which is what sbx builds.
    pub staged: PathBuf,
    /// Of the staged files: paths, contents, whether executable.
    pub hash: String,
    pub name: String,
    /// What it installs (`provides`), e.g. `task@3.53.1`.
    pub tools: Vec<String>,
    /// What it tells the agent about them.
    pub guidance: Option<String>,
    /// Hosts the sandbox may reach because of it (`host:port`).
    pub network: Vec<String>,
    /// Hosts its install commands may reach while they run.
    pub install_network: Vec<String>,
    /// Commands it runs inside the sandbox.
    pub hooks: Vec<Hook>,
}

/// What a sandbox was made with, kept in its record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    #[serde(default)]
    pub name: String,
    pub hash: String,
    pub tools: Vec<String>,
    #[serde(default)]
    pub guidance: Option<String>,
}

impl Kit {
    pub fn applied(&self) -> Applied {
        Applied {
            name: self.name.clone(),
            hash: self.hash.clone(),
            tools: self.tools.clone(),
            guidance: self.guidance.clone(),
        }
    }

    /// The approval card's lines.
    pub fn details(&self) -> Vec<(String, String)> {
        let mut d = vec![
            (
                if self.personal { "Your kit" } else { "Project kit" }.into(),
                format!("{} ({})", self.name, self.source.display()),
            ),
            (
                "Installs".into(),
                if self.tools.is_empty() {
                    "(it doesn't say)".into()
                } else {
                    self.tools.join(", ")
                },
            ),
            (
                "While it builds".into(),
                "sbx can't restrict network access during this kit's build: its recipe can reach any host. It builds in sbx's builder sandbox, with none of your files or keys.".into(),
            ),
        ];
        let runs = |when: When| -> Vec<String> {
            self.hooks
                .iter()
                .filter(|h| h.when == when)
                .map(|h| match (&h.user, when) {
                    (Some(u), _) => format!("{} (as {u})", h.command),
                    (None, When::Install) => format!("{} (as root)", h.command),
                    (None, When::Startup) => h.command.clone(),
                })
                .collect()
        };
        let install = runs(When::Install);
        if !install.is_empty() {
            d.push((
                "When a sandbox is made, runs".into(),
                format!(
                    "{} (inside the sandbox, with your project folder)",
                    install.join("; ")
                ),
            ));
        }
        if !install.is_empty() || !self.install_network.is_empty() {
            d.push((
                "While a sandbox is made, may reach".into(),
                if self.install_network.is_empty() {
                    "nothing more".into()
                } else {
                    self.install_network.join(", ")
                },
            ));
        }
        let startup = runs(When::Startup);
        if !startup.is_empty() {
            d.push((
                "Each time it starts, runs".into(),
                format!(
                    "{} (inside the sandbox, with your project folder)",
                    startup.join("; ")
                ),
            ));
        }
        d.push((
            "Sandboxes may reach".into(),
            if self.network.is_empty() {
                "nothing more".into()
            } else {
                self.network.join(", ")
            },
        ));
        d.push(("Files".into(), format!("hash {}", &self.hash[..12])));
        if let Some(g) = &self.guidance {
            d.push(("Tells the agent".into(), g.clone()));
        }
        d
    }
}

/// The project's kit folder, if it has one (a real folder, not a link).
pub fn find(root: &Path) -> Option<PathBuf> {
    let dir = root.join(DIR);
    std::fs::symlink_metadata(&dir)
        .ok()
        .filter(|m| m.is_dir())
        .map(|_| dir)
}

/// Stage `root`'s kit into `into` (replacing what's there), hash and check
/// it. `Ok(None)`: the project has no kit.
pub fn stage(root: &Path, into: &Path) -> anyhow::Result<Option<Kit>> {
    let Some(source) = find(root) else {
        return Ok(None);
    };
    stage_from(&source, into, false).map(Some)
}

/// Stage one of the developer's own kits (a folder on this machine).
pub fn stage_personal(source: &Path, into: &Path) -> anyhow::Result<Kit> {
    let real = std::fs::symlink_metadata(source).is_ok_and(|m| m.is_dir());
    if !real {
        anyhow::bail!("your sandbox kit {} isn't a folder", source.display());
    }
    stage_from(source, into, true)
}

fn stage_from(source: &Path, into: &Path, personal: bool) -> anyhow::Result<Kit> {
    let label = if personal {
        source.display().to_string()
    } else {
        DIR.to_owned()
    };
    let files = read_files(source, &label)?;
    let _ = std::fs::remove_dir_all(into);
    std::fs::create_dir_all(into)?;
    for (rel, bytes, exec) in &files {
        let path = into.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, bytes)?;
        // Windows has no executable bit to keep.
        #[cfg(not(unix))]
        let _ = exec;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if *exec { 0o755 } else { 0o644 };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
        }
    }
    let checked = check(&files, &label)?;
    Ok(Kit {
        source: source.to_path_buf(),
        personal,
        staged: into.to_path_buf(),
        hash: hash(&files),
        name: checked.name,
        tools: checked.tools,
        guidance: checked.guidance,
        network: checked.network,
        install_network: checked.install_network,
        hooks: checked.hooks,
    })
}

type Files = Vec<(String, Vec<u8>, bool)>;

/// Every file under `dir`, by relative path: plain files only, within
/// bounds.
fn read_files(dir: &Path, label: &str) -> anyhow::Result<Files> {
    let mut out = Vec::new();
    let mut total = 0u64;
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(dir.join(&rel))?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name();
            let rel = rel.join(&name);
            let shown = rel.display();
            // Not followed: a link could reach anywhere on this machine.
            let kind = e.file_type()?;
            if kind.is_symlink() {
                anyhow::bail!("{label}/{shown} is a link; a kit can only hold plain files");
            }
            if kind.is_dir() {
                stack.push(rel);
                continue;
            }
            if !kind.is_file() {
                anyhow::bail!("{label}/{shown} isn't a plain file");
            }
            let meta = e.metadata()?;
            total += meta.len();
            if out.len() >= MAX_FILES || total > MAX_BYTES {
                anyhow::bail!(
                    "{label} is too big for a kit (at most {MAX_FILES} files, {} MB)",
                    MAX_BYTES / 1024 / 1024
                );
            }
            #[cfg(unix)]
            let exec = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let exec = false;
            let text = rel
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("{label} has a file name that isn't text"))?
                .replace('\\', "/");
            out.push((text, std::fs::read(dir.join(&rel))?, exec));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn hash(files: &Files) -> String {
    let mut h = Sha256::new();
    for (rel, bytes, exec) in files {
        h.update((rel.len() as u64).to_le_bytes());
        h.update(rel.as_bytes());
        h.update([u8::from(*exec)]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

struct Checked {
    name: String,
    tools: Vec<String>,
    guidance: Option<String>,
    network: Vec<String>,
    install_network: Vec<String>,
    hooks: Vec<Hook>,
}

/// Find the descriptor and check it's a kit hex can hand to sbx: a v3
/// mixin with only tools, guidance, exact network rules and commands run
/// inside the sandbox.
fn check(files: &Files, label: &str) -> anyhow::Result<Checked> {
    let descriptors: Vec<_> = files
        .iter()
        .filter(|(rel, ..)| !rel.contains('/') && (rel.ends_with(".yaml") || rel.ends_with(".yml")))
        .collect();
    let [(rel, bytes, _)] = descriptors.as_slice() else {
        anyhow::bail!(
            "{label} needs exactly one kit descriptor (a .yaml file) at its top; it has {}",
            descriptors.len()
        );
    };
    let text = std::str::from_utf8(bytes)?;
    let v: Value = serde_yaml_ng::from_str(text)
        .map_err(|e| anyhow::anyhow!("{label}/{rel} isn't valid YAML: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("{label}/{rel} isn't a kit descriptor"))?;
    for key in obj.keys() {
        if !FIELDS.contains(&key.as_str()) {
            anyhow::bail!("hex doesn't support `{key}` in a sandbox kit yet");
        }
    }
    if obj.get("schemaVersion").and_then(as_text).as_deref() != Some("3") {
        anyhow::bail!("{label}/{rel}: hex supports kits with schemaVersion \"3\"");
    }
    if obj.get("kind").and_then(Value::as_str) != Some("mixin") {
        anyhow::bail!(
            "{label}/{rel}: a sandbox kit is a mixin (`kind: mixin`) over the agent's kit"
        );
    }
    if let Some(d) = obj.get("dockerfile") {
        let d = d.as_str().unwrap_or_default();
        let inside = Path::new(d)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
        if !inside || !files.iter().any(|(r, ..)| r == d) {
            anyhow::bail!("{label}/{rel}: its dockerfile must be a file in the kit");
        }
    }
    // `${{ kit.args.NAME }}` is the argument's default (hex passes none).
    let args: Vec<(String, String)> = obj
        .get("args")
        .and_then(Value::as_object)
        .map(|a| {
            a.iter()
                .filter_map(|(k, v)| Some((k.clone(), as_text(&v["default"])?)))
                .collect()
        })
        .unwrap_or_default();
    let fill = |text: &str| {
        let mut text = text.to_owned();
        for (k, v) in &args {
            for form in [
                format!("${{{{ kit.args.{k} }}}}"),
                format!("${{{{kit.args.{k}}}}}"),
            ] {
                text = text.replace(&form, v);
            }
        }
        text
    };
    let strings = |key: &str| -> Vec<String> {
        obj.get(key)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(as_text).map(|t| fill(&t)).collect())
            .unwrap_or_default()
    };
    let mut network = Vec::new();
    let mut install_network = Vec::new();
    let mut guidance = None;
    let mut hooks = Vec::new();
    for cap in obj
        .get("capabilities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = cap["type"].as_str().unwrap_or_default();
        let config = &cap["config"];
        if kind == NETWORK {
            let (runtime, install) = network_rules(config)?;
            network.extend(runtime);
            install_network.extend(install);
        } else if kind == LIFECYCLE {
            if !hooks.is_empty() {
                anyhow::bail!("{label}/{rel}: a kit has one lifecycle entry");
            }
            hooks = lifecycle(config, &fill)?;
        } else if CONTEXT.contains(&kind) {
            for key in config.as_object().into_iter().flat_map(|o| o.keys()) {
                // Body only: where it lands is the agent's, not the kit's.
                if !["content", "delivery", "<<"].contains(&key.as_str()) {
                    anyhow::bail!(
                        "hex doesn't let a sandbox kit set `{key}` in its agent guidance"
                    );
                }
            }
            if guidance.is_none()
                && let Some(c) = config["content"].as_str()
            {
                let c = fill(c);
                let c = c.trim();
                guidance = Some(if c.len() > MAX_GUIDANCE {
                    let mut end = MAX_GUIDANCE;
                    while !c.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{}…", &c[..end])
                } else {
                    c.to_owned()
                });
            }
        } else {
            anyhow::bail!(
                "hex doesn't support the `{kind}` capability in a sandbox kit yet (it supports tools, agent guidance, exact network rules and lifecycle commands)"
            );
        }
    }
    Ok(Checked {
        name: obj
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or("project kit")
            .to_owned(),
        tools: strings("provides"),
        guidance,
        network,
        install_network,
        hooks,
    })
}

/// `runtime.allow` and `install.allow` as exact `host:port` rules;
/// nothing wider.
fn network_rules(config: &Value) -> anyhow::Result<(Vec<String>, Vec<String>)> {
    let obj = config.as_object().cloned().unwrap_or_default();
    for key in obj.keys() {
        if key != "runtime" && key != "install" {
            anyhow::bail!(
                "hex supports only `runtime` and `install` network rules in a sandbox kit"
            );
        }
    }
    let rules = |phase: &str| -> anyhow::Result<Vec<String>> {
        let rules = obj.get(phase).cloned().unwrap_or(Value::Null);
        for key in rules.as_object().into_iter().flat_map(|o| o.keys()) {
            if key != "allow" {
                anyhow::bail!("hex supports only `allow` network rules in a sandbox kit");
            }
        }
        let mut out = Vec::new();
        for rule in rules["allow"].as_array().into_iter().flatten() {
            let rule = rule.as_str().unwrap_or_default();
            let exact = rule.rsplit_once(':').is_some_and(|(host, port)| {
                !host.is_empty()
                    && host
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
                    && port.parse::<u16>().is_ok()
            });
            if !exact {
                anyhow::bail!(
                    "network rule {rule:?}: hex supports exact `host:port` rules in a sandbox kit, no wildcards"
                );
            }
            out.push(rule.to_owned());
        }
        Ok(out)
    };
    Ok((rules("runtime")?, rules("install")?))
}

/// `lifecycle@1`'s `install` and `startup` commands. They run inside the
/// sandbox; hex shows each, and refuses what it can't show plainly
/// (generated files, a changed agent command, this machine's variables).
fn lifecycle(config: &Value, fill: &dyn Fn(&str) -> String) -> anyhow::Result<Vec<Hook>> {
    let obj = config.as_object().cloned().unwrap_or_default();
    for key in obj.keys() {
        if key != "install" && key != "startup" {
            anyhow::bail!(
                "hex supports `install` and `startup` commands in a kit's lifecycle, not `{key}`"
            );
        }
    }
    let mut out = Vec::new();
    for (phase, when) in [("install", When::Install), ("startup", When::Startup)] {
        for hook in obj
            .get(phase)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let h = hook
                .as_object()
                .ok_or_else(|| anyhow::anyhow!("a lifecycle `{phase}` entry isn't a command"))?;
            for key in h.keys() {
                let known = ["command", "user", "env", "description"].contains(&key.as_str())
                    || (when == When::Startup && key == "background");
                if !known {
                    anyhow::bail!("hex doesn't support `{key}` in a kit's `{phase}` command");
                }
            }
            let command = match &h.get("command") {
                Some(Value::String(c)) => c.clone(),
                Some(Value::Array(parts)) if !parts.is_empty() => parts
                    .iter()
                    .map(|p| {
                        let p = p.as_str().unwrap_or_default();
                        if p.is_empty() || p.contains(char::is_whitespace) {
                            format!("'{p}'")
                        } else {
                            p.to_owned()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => anyhow::bail!("a kit's `{phase}` entry needs a `command`"),
            };
            for name in h.get("env").and_then(Value::as_array).into_iter().flatten() {
                let name = name.as_str().unwrap_or_default();
                if !HOOK_ENV.contains(&name) {
                    anyhow::bail!(
                        "a kit's commands may only be given {} (not {name})",
                        HOOK_ENV.join(", ")
                    );
                }
            }
            out.push(Hook {
                when,
                command: fill(command.trim()),
                user: h.get("user").and_then(as_text),
            });
        }
    }
    Ok(out)
}

/// A string, or a number written as one (`schemaVersion: 3`).
fn as_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// A line or two for hex's instructions inside: what the kits installed
/// (the org's, then the developer's own, then the project's).
pub fn instructions(
    org: Option<&OrgApplied>,
    own: &[Applied],
    project: Option<&Applied>,
) -> Option<String> {
    let org_guidance = org.and_then(|o| o.guidance.as_deref());
    let kits: Vec<(&Applied, String)> = own
        .iter()
        .map(|a| (a, format!("your sandbox kit {}", a.name)))
        .chain(project.map(|a| (a, "the project's sandbox kit".to_owned())))
        .collect();
    let said = |a: &Applied| !a.tools.is_empty() || a.guidance.is_some();
    if org_guidance.is_none() && !kits.iter().any(|(a, _)| said(a)) {
        return None;
    }
    let mut text = String::from("\n## This project's tools\n\n");
    if let Some(g) = org_guidance {
        text.push_str(g);
        text.push_str("\n\n");
    }
    for (a, whose) in &kits {
        if !a.tools.is_empty() {
            let shown: Vec<String> = a.tools.iter().map(|t| t.replace('@', " ")).collect();
            text.push_str(&format!(
                "Already installed by {whose}: {}. Use them; don't install them again.\n",
                shown.join(", ")
            ));
        }
        if let Some(g) = &a.guidance {
            text.push('\n');
            text.push_str(g);
            text.push('\n');
        }
    }
    Some(text)
}

/* ---------- the org's kit (Phase 2) ---------- */

/// The org's base kit from settings (`[sandbox.org_kit]`): a published,
/// signed kit every project's sandboxes start from, beneath the project's
/// own. Pinned by digest, so what's approved is what's used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgKit {
    pub reference: String,
    pub trust: Trust,
}

/// Who must have signed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// A PEM public key (key-based signing).
    Key(PathBuf),
    /// Keyless (Sigstore): the exact signer identity and OIDC issuer.
    Identity { identity: String, issuer: String },
}

/// What a sandbox was made with from the org's kit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgApplied {
    pub reference: String,
    pub name: String,
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub guidance: Option<String>,
}

/// The org kit for a project (the worktree's top), from settings: `None`
/// when there's none, or the project opts out (`"off"`); a project may
/// name another reference.
pub fn org_for(root: &Path) -> Result<Option<OrgKit>, String> {
    let Some(v) = crate::approvals::setting_value(&["sandbox", "org_kit"]) else {
        return Ok(None);
    };
    org_from(&v, root)
}

fn org_from(v: &toml::Value, root: &Path) -> Result<Option<OrgKit>, String> {
    let text = |k: &str| {
        v.get(k)
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let mut reference = text("ref");
    if let Some(own) = v
        .get("projects")
        .and_then(|p| p.get(root.display().to_string().as_str()))
        .and_then(toml::Value::as_str)
        .map(str::trim)
    {
        if own == "off" {
            return Ok(None);
        }
        if !own.is_empty() {
            reference = Some(own.to_owned());
        }
    }
    let Some(reference) = reference else {
        return Ok(None);
    };
    if !reference.contains("@sha256:") {
        return Err(format!(
            "the org sandbox kit {reference} isn't pinned: name it by digest (…@sha256:…), so what's approved is what's used"
        ));
    }
    let trust = match (text("key"), text("identity"), text("issuer")) {
        (Some(key), _, _) => Trust::Key(match key.strip_prefix("~/") {
            Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
            None => PathBuf::from(key),
        }),
        (None, Some(identity), Some(issuer)) => Trust::Identity { identity, issuer },
        _ => {
            return Err(
                "the org sandbox kit needs a signer: a public `key`, or the signer's `identity` and `issuer`"
                    .into(),
            );
        }
    };
    Ok(Some(OrgKit { reference, trust }))
}

/// Check the org kit's signature with sbx, then read what it declares
/// (from the published kit; nothing is built). Blocks.
pub fn check_org(org: &OrgKit) -> Result<OrgApplied, String> {
    let sbx = crate::sandbox::sbx().ok_or("sbx isn't installed")?;
    let mut verify = std::process::Command::new(&sbx);
    verify.args(["kit", "verify", &org.reference, "--json"]);
    match &org.trust {
        Trust::Key(key) => {
            verify.arg("--key").arg(key);
        }
        Trust::Identity { identity, issuer } => {
            verify.args([
                "--certificate-identity",
                identity,
                "--certificate-oidc-issuer",
                issuer,
            ]);
        }
    }
    let out = run(&mut verify)?;
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if v["verified"] != true {
        let why = v["error"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| String::from_utf8_lossy(&out.stderr).trim().to_owned());
        return Err(format!(
            "the org sandbox kit {} didn't pass its signature check: {why}",
            org.reference
        ));
    }
    let out =
        run(std::process::Command::new(&sbx).args(["kit", "inspect", &org.reference, "--json"]))?;
    let v: Value = serde_json::from_slice(&out.stdout).map_err(|_| {
        format!(
            "couldn't read the org sandbox kit {}: {}",
            org.reference,
            String::from_utf8_lossy(&out.stderr).trim()
        )
    })?;
    if v["kind"] != "mixin" {
        return Err(format!(
            "the org sandbox kit {} isn't a mixin (it's {})",
            org.reference, v["kind"]
        ));
    }
    Ok(OrgApplied {
        reference: org.reference.clone(),
        name: v["displayName"]
            .as_str()
            .or(v["name"].as_str())
            .unwrap_or("org kit")
            .to_owned(),
        network: v["permissions"]["network"]["allow"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|h| h.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        guidance: v["agentInstructions"]["content"]
            .as_str()
            .map(|c| c.trim().chars().take(MAX_GUIDANCE).collect()),
    })
}

/// `cmd` with its output, within two minutes (a registry can be slow).
fn run(cmd: &mut std::process::Command) -> Result<std::process::Output, String> {
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't run sbx: {e}"))?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().map_err(|e| e.to_string()),
            Ok(None) if start.elapsed() < std::time::Duration::from_secs(120) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("sbx took too long checking the org sandbox kit".into());
            }
        }
    }
}

impl OrgApplied {
    /// The approval card's lines for it.
    pub fn details(&self) -> Vec<(String, String)> {
        let mut d = vec![
            (
                "Org kit".into(),
                format!("{} ({}), signature checked", self.name, self.reference),
            ),
            (
                "Org kit may reach".into(),
                if self.network.is_empty() {
                    "nothing more".into()
                } else {
                    self.network.join(", ")
                },
            ),
        ];
        if let Some(g) = &self.guidance {
            d.push(("Org kit tells the agent".into(), g.clone()));
        }
        d
    }
}

/// Kits the developer approved: by project (the worktree's top) and hash,
/// and org kits by their pinned reference.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Approved {
    #[serde(default)]
    projects: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default)]
    org: Vec<String>,
    /// The developer's own kits, by folder and hash.
    #[serde(default)]
    own: std::collections::BTreeMap<String, Vec<String>>,
}

pub fn org_approved(reference: &str) -> bool {
    approved_list().org.iter().any(|r| r == reference)
}

pub fn approve_org(reference: &str) -> anyhow::Result<()> {
    let mut all = approved_list();
    if !all.org.iter().any(|r| r == reference) {
        all.org.push(reference.to_owned());
    }
    save(&all)
}

fn save(all: &Approved) -> anyhow::Result<()> {
    let file = approvals_file().ok_or_else(|| anyhow::anyhow!("no state folder"))?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, serde_json::to_vec_pretty(all)?)?;
    Ok(())
}

fn approvals_file() -> Option<PathBuf> {
    crate::workspace::state_dir().map(|d| d.join("kits.json"))
}

fn approved_list() -> Approved {
    approvals_file()
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn is_approved(root: &Path, hash: &str) -> bool {
    approved_list()
        .projects
        .get(&root.display().to_string())
        .is_some_and(|h| h.iter().any(|x| x == hash))
}

/// The developer's own kit at `source`, as it is now (`hash`), approved.
pub fn own_approved(source: &Path, hash: &str) -> bool {
    approved_list()
        .own
        .get(&source.display().to_string())
        .is_some_and(|h| h.iter().any(|x| x == hash))
}

pub fn approve_own(source: &Path, hash: &str) -> anyhow::Result<()> {
    let mut all = approved_list();
    let list = all.own.entry(source.display().to_string()).or_default();
    if !list.iter().any(|x| x == hash) {
        list.push(hash.to_owned());
    }
    save(&all)
}

/// The kits a new local sandbox for `root` would start with, in order,
/// for the cast dialog: read and checked, never built; the org kit by its
/// reference (its signature is checked when the sandbox is made).
pub fn layers(root: &Path, scratch: &Path) -> Vec<hex_protocol::KitLayer> {
    use hex_protocol::KitLayer;
    let mut out = Vec::new();
    match org_for(root) {
        Ok(Some(o)) => out.push(KitLayer {
            layer: "org".into(),
            name: "Org kit".into(),
            detail: o.reference.clone(),
            asks: !org_approved(&o.reference),
            problem: None,
        }),
        Ok(None) => {}
        Err(e) => out.push(KitLayer {
            layer: "org".into(),
            name: "Org kit".into(),
            detail: String::new(),
            asks: false,
            problem: Some(e),
        }),
    }
    let installs = |k: &Kit| {
        if k.tools.is_empty() {
            String::new()
        } else {
            format!(" · {}", k.tools.join(", "))
        }
    };
    for (i, source) in own_for(root).iter().enumerate() {
        let into = scratch.join(format!("own-{i}"));
        out.push(match stage_personal(source, &into) {
            Ok(k) => KitLayer {
                layer: "yours".into(),
                name: k.name.clone(),
                detail: format!("{}{}", source.display(), installs(&k)),
                asks: !own_approved(source, &k.hash),
                problem: None,
            },
            Err(e) => KitLayer {
                layer: "yours".into(),
                name: source.display().to_string(),
                detail: String::new(),
                asks: false,
                problem: Some(format!("{e:#}")),
            },
        });
    }
    match stage(root, &scratch.join("project")) {
        Ok(Some(k)) => out.push(KitLayer {
            layer: "project".into(),
            name: k.name.clone(),
            detail: format!("{DIR}{}", installs(&k)),
            asks: !is_approved(root, &k.hash),
            problem: None,
        }),
        Ok(None) => {}
        Err(e) => out.push(KitLayer {
            layer: "project".into(),
            name: "Project kit".into(),
            detail: DIR.into(),
            asks: false,
            problem: Some(format!("{e:#}")),
        }),
    }
    let _ = std::fs::remove_dir_all(scratch);
    out
}

/* ---------- the developer's own kits ---------- */

/// The developer's own kits for a project (the worktree's top), from
/// settings, in order:
///
/// ```toml
/// [[sandbox.kits]]
/// path = "~/kits/node"
/// folders = ["~/src/web"]   # where it's used; none: everywhere
/// ```
pub fn own_for(root: &Path) -> Vec<PathBuf> {
    crate::approvals::setting_value(&["sandbox", "kits"])
        .map(|v| own_from(&v, root))
        .unwrap_or_default()
}

fn own_from(v: &toml::Value, root: &Path) -> Vec<PathBuf> {
    let home = |p: &str| match p.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => PathBuf::from(p),
    };
    let mut out = Vec::new();
    for kit in v.as_array().into_iter().flatten() {
        let Some(path) = kit
            .get("path")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|p| !p.is_empty())
        else {
            continue;
        };
        let folders: Vec<PathBuf> = kit
            .get("folders")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(|f| {
                let f = home(f);
                dunce::canonicalize(&f).unwrap_or(f)
            })
            .collect();
        if folders.is_empty() || folders.iter().any(|f| root.starts_with(f)) {
            let path = home(path);
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

pub fn approve(root: &Path, hash: &str) -> anyhow::Result<()> {
    let mut all = approved_list();
    let list = all.projects.entry(root.display().to_string()).or_default();
    if !list.iter().any(|x| x == hash) {
        list.push(hash.to_owned());
    }
    save(&all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kit(files: &[(&str, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (rel, text) in files {
            let p = root.path().join(DIR).join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        root
    }

    const GOOD: &str = r#"# syntax=docker/sandbox-kit:3
schemaVersion: "3"
kind: mixin
displayName: Node tools
provides: ["node@22.11.0", "pnpm@9.12.0"]
capabilities:
  - type: com.docker.sandbox/network-policy@1
    config:
      runtime:
        allow: [registry.npmjs.org:443]
  - type: com.docker.sandbox/agent-context@1
    optional: true
    config:
      content: |
        Run `pnpm test` for the tests.
"#;

    #[test]
    fn a_kit_is_staged_hashed_and_read() {
        let root = kit(&[("tools.yaml", GOOD), ("tools.dockerfile", "FROM scratch\n")]);
        let into = root.path().join("staged");
        let k = stage(root.path(), &into).unwrap().unwrap();
        assert_eq!(k.name, "Node tools");
        assert_eq!(k.tools, ["node@22.11.0", "pnpm@9.12.0"]);
        assert_eq!(k.network, ["registry.npmjs.org:443"]);
        assert_eq!(
            k.guidance.as_deref(),
            Some("Run `pnpm test` for the tests.")
        );
        assert_eq!(
            std::fs::read_to_string(into.join("tools.dockerfile")).unwrap(),
            "FROM scratch\n"
        );
        // The same files, the same hash; any change, another.
        let again = stage(root.path(), &root.path().join("again"))
            .unwrap()
            .unwrap();
        assert_eq!(again.hash, k.hash);
        std::fs::write(
            root.path().join(DIR).join("tools.dockerfile"),
            "FROM scratch\n\n",
        )
        .unwrap();
        let changed = stage(root.path(), &into).unwrap().unwrap();
        assert_ne!(changed.hash, k.hash);
        std::fs::remove_file(root.path().join(DIR).join("tools.dockerfile")).unwrap();
        assert_ne!(
            stage(root.path(), &into).unwrap().unwrap().hash,
            changed.hash
        );
        // No kit: nothing to do.
        let none = tempfile::tempdir().unwrap();
        assert!(
            stage(none.path(), &none.path().join("s"))
                .unwrap()
                .is_none()
        );
        // The note inside lists what's installed.
        let text = instructions(None, &[], Some(&k.applied())).unwrap();
        assert!(text.contains("node 22.11.0, pnpm 9.12.0"), "{text}");
    }

    #[test]
    fn the_org_kit_is_read_from_settings() {
        let root = Path::new("/p/app");
        let v: toml::Value = toml::from_str(
            "ref = \"docker.io/acme/devbox@sha256:abc\"\nkey = \"/k/org.pub\"\n[projects]\n\"/p/other\" = \"off\"\n\"/p/own\" = \"docker.io/acme/web@sha256:def\"\n",
        )
        .unwrap();
        let org = org_from(&v, root).unwrap().unwrap();
        assert_eq!(org.reference, "docker.io/acme/devbox@sha256:abc");
        assert_eq!(org.trust, Trust::Key("/k/org.pub".into()));
        assert!(org_from(&v, Path::new("/p/other")).unwrap().is_none());
        assert_eq!(
            org_from(&v, Path::new("/p/own"))
                .unwrap()
                .unwrap()
                .reference,
            "docker.io/acme/web@sha256:def"
        );
        // A tag can move: refused. So is a kit nobody has to have signed.
        let tag: toml::Value =
            toml::from_str("ref = \"docker.io/acme/devbox:1\"\nkey = \"/k\"\n").unwrap();
        assert!(org_from(&tag, root).unwrap_err().contains("pinned"));
        let unsigned: toml::Value =
            toml::from_str("ref = \"docker.io/acme/devbox@sha256:abc\"\n").unwrap();
        assert!(org_from(&unsigned, root).unwrap_err().contains("signer"));
        let keyless: toml::Value = toml::from_str(
            "ref = \"docker.io/acme/devbox@sha256:abc\"\nidentity = \"https://github.com/acme/kits/.github/workflows/publish.yml@refs/heads/main\"\nissuer = \"https://token.actions.githubusercontent.com\"\n",
        )
        .unwrap();
        assert!(matches!(
            org_from(&keyless, root).unwrap().unwrap().trust,
            Trust::Identity { .. }
        ));
        let empty: toml::Value = toml::from_str("ref = \"\"\n").unwrap();
        assert!(org_from(&empty, root).unwrap().is_none());
    }

    #[test]
    fn arguments_take_their_defaults() {
        let yaml = "schemaVersion: \"3\"\nkind: mixin\nargs:\n  v:\n    default: \"1.36.0\"\nprovides: [\"just@${{ kit.args.v }}\"]\n";
        let root = kit(&[("k.yaml", yaml)]);
        let k = stage(root.path(), &root.path().join("s")).unwrap().unwrap();
        assert_eq!(k.tools, ["just@1.36.0"]);
    }

    #[test]
    fn what_hex_does_not_support_is_refused() {
        let refused = |yaml: &str, want: &str| {
            let root = kit(&[("k.yaml", yaml)]);
            let e = stage(root.path(), &root.path().join("s"))
                .unwrap_err()
                .to_string();
            assert!(e.contains(want), "{e}");
        };
        let base = "schemaVersion: \"3\"\nkind: mixin\n";
        refused(
            &format!(
                "{base}capabilities:\n  - type: com.docker.sandbox/credentials@1\n    config: {{}}\n"
            ),
            "credentials@1",
        );
        let hooks = |config: &str| {
            format!(
                "{base}capabilities:\n  - type: com.docker.sandbox/lifecycle@1\n    config:\n{config}"
            )
        };
        refused(
            &hooks("      files:\n        - path: /x\n          content: y\n"),
            "`files`",
        );
        refused(&hooks("      interactive: [--yolo]\n"), "`interactive`");
        refused(
            &hooks("      install:\n        - command: env\n          env: [GITHUB_TOKEN]\n"),
            "GITHUB_TOKEN",
        );
        refused(
            &hooks("      install:\n        - user: root\n"),
            "`command`",
        );
        refused(
            &hooks("      install:\n        - command: x\n          background: true\n"),
            "`background`",
        );
        refused(
            &format!(
                "{base}capabilities:\n  - type: com.docker.sandbox/network-policy@1\n    config:\n      runtime:\n        allow: [\"*.npmjs.org:443\"]\n"
            ),
            "no wildcards",
        );
        refused(
            &format!(
                "{base}capabilities:\n  - type: com.docker.sandbox/agent-context@2\n    config:\n      directory: /home/agent/.claude\n      content: x\n"
            ),
            "`directory`",
        );
        refused(&format!("{base}kits: [a, b]\n"), "`kits`");
        refused("schemaVersion: \"3\"\nkind: agent\n", "mixin");
        refused(
            &format!("{base}dockerfile: ../../etc/passwd\n"),
            "dockerfile",
        );
        let root = kit(&[("a.yaml", base), ("b.yaml", base)]);
        assert!(stage(root.path(), &root.path().join("s")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_refused() {
        let root = kit(&[("k.yaml", GOOD)]);
        std::os::unix::fs::symlink("/etc/hostname", root.path().join(DIR).join("x")).unwrap();
        let e = stage(root.path(), &root.path().join("s"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("is a link"), "{e}");
        // The kit folder itself as a link: not a kit.
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(other.path().join(".hex")).unwrap();
        std::os::unix::fs::symlink(root.path().join(DIR), other.path().join(DIR)).unwrap();
        assert!(find(other.path()).is_none());
    }

    #[test]
    fn commands_run_inside_are_shown() {
        let yaml = r#"schemaVersion: "3"
kind: mixin
displayName: Node
args:
  flags: { default: "--no-audit" }
capabilities:
  - type: com.docker.sandbox/network-policy@1
    config:
      install: { allow: [registry.npmjs.org:443] }
      runtime: { allow: [registry.npmjs.org:443] }
  - type: com.docker.sandbox/lifecycle@1
    config:
      install:
        - command: [sh, -c, 'cd "$WORKSPACE_DIR" && npm ci']
          env: [WORKSPACE_DIR]
          description: Dependencies
      startup:
        - command: npm install ${{ kit.args.flags }}
          user: agent
          background: false
"#;
        let root = kit(&[("node.yaml", yaml)]);
        let k = stage(root.path(), &root.path().join("s")).unwrap().unwrap();
        assert_eq!(k.install_network, ["registry.npmjs.org:443"]);
        assert_eq!(k.network, ["registry.npmjs.org:443"]);
        assert_eq!(
            k.hooks,
            [
                Hook {
                    when: When::Install,
                    command: r#"sh -c 'cd "$WORKSPACE_DIR" && npm ci'"#.into(),
                    user: None,
                },
                Hook {
                    when: When::Startup,
                    command: "npm install --no-audit".into(),
                    user: Some("agent".into()),
                },
            ]
        );
        let card = format!("{:?}", k.details());
        assert!(card.contains("npm ci' (as root)"), "{card}");
        assert!(card.contains("Each time it starts"), "{card}");
        assert!(card.contains("npm install --no-audit (as agent)"), "{card}");
    }

    #[test]
    fn own_kits_go_where_they_are_wanted() {
        let v: toml::Value = toml::from_str(
            "[[kits]]\npath = \"/k/node\"\nfolders = [\"/p/web\"]\n[[kits]]\npath = \"/k/maven\"\nfolders = [\"/p/api\", \"/p/batch\"]\n[[kits]]\npath = \"/k/everywhere\"\n[[kits]]\npath = \" \"\n",
        )
        .unwrap();
        let v = &v["kits"];
        let at = |p: &str| own_from(v, Path::new(p));
        assert_eq!(
            at("/p/web"),
            [PathBuf::from("/k/node"), "/k/everywhere".into()]
        );
        assert_eq!(
            at("/p/web/app"),
            [PathBuf::from("/k/node"), "/k/everywhere".into()]
        );
        assert_eq!(
            at("/p/batch"),
            [PathBuf::from("/k/maven"), "/k/everywhere".into()]
        );
        assert_eq!(at("/p/webby"), [PathBuf::from("/k/everywhere")]);
    }

    #[test]
    fn an_own_kit_is_staged_from_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("node");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("node.yaml"), GOOD).unwrap();
        let k = stage_personal(&src, &dir.path().join("s")).unwrap();
        assert!(k.personal);
        assert_eq!(k.details()[0].0, "Your kit");
        assert!(stage_personal(&dir.path().join("none"), &dir.path().join("t")).is_err());
        let text = instructions(None, &[k.applied()], None).unwrap();
        assert!(
            text.contains("your sandbox kit Node tools: node 22.11.0"),
            "{text}"
        );
    }

    /// A real signed kit, with real sbx (`docs/KITS.md` says how to make one
    /// on this machine). Set HEX_LIVE_ORG_KIT to its `…@sha256:` reference,
    /// HEX_LIVE_ORG_KIT_KEY to the public key it was signed with and
    /// HEX_LIVE_ORG_KIT_OTHER_KEY to any other public key.
    #[test]
    #[ignore]
    fn live_a_signed_org_kit_is_checked() {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let reference = var("HEX_LIVE_ORG_KIT");
        let org = |key: String| OrgKit {
            reference: reference.clone(),
            trust: Trust::Key(PathBuf::from(key)),
        };
        // Someone else's key: refused, with sbx's reason.
        let e = check_org(&org(var("HEX_LIVE_ORG_KIT_OTHER_KEY"))).unwrap_err();
        assert!(e.contains("didn't pass its signature check"), "{e}");
        assert!(e.contains("verif"), "{e}");
        // The signer's key: it passes, and hex reads the kit, or says why
        // sbx won't let it (the registry isn't in sbx's kit.allowedSources).
        match check_org(&org(var("HEX_LIVE_ORG_KIT_KEY"))) {
            Ok(applied) => {
                eprintln!("read: {applied:?}");
                assert_eq!(applied.reference, reference);
                assert!(applied.network.iter().any(|h| h == "github.com:443"));
                assert!(applied.guidance.is_some_and(|g| g.contains("just")));
            }
            Err(e) => {
                eprintln!("{e}");
                assert!(!e.contains("signature check"), "{e}");
                assert!(e.contains("allowlist"), "{e}");
            }
        }
    }
}
