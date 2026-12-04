//! A project's sandbox kit (docs/KITS.md): the tools its sandboxes need,
//! as an sbx kit mixin committed at `.hex/sandbox/` in the worktree, built
//! once (in sbx's builder sandbox) and layered over the agent's kit.
//!
//! hex reads it before sbx does: a bounded copy is staged (no links or
//! special files), hashed, and its descriptor checked against what hex
//! supports, so the developer approves exactly the files that get built.
//! The same folder works with plain `sbx create <agent> --kit
//! ./.hex/sandbox/`.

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
const CONTEXT: &[&str] = &[
    "com.docker.sandbox/agent-context@1",
    "com.docker.sandbox/agent-context@2",
];

/// A project's kit, staged and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kit {
    /// Its folder in the project.
    pub source: PathBuf,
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
}

/// What a sandbox was made with, kept in its record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    pub hash: String,
    pub tools: Vec<String>,
    #[serde(default)]
    pub guidance: Option<String>,
}

impl Kit {
    pub fn applied(&self) -> Applied {
        Applied {
            hash: self.hash.clone(),
            tools: self.tools.clone(),
            guidance: self.guidance.clone(),
        }
    }

    /// The approval card's lines.
    pub fn details(&self) -> Vec<(String, String)> {
        let mut d = vec![
            ("Kit".into(), format!("{} ({})", self.name, self.source.display())),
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
            (
                "Sandboxes may reach".into(),
                if self.network.is_empty() {
                    "nothing more".into()
                } else {
                    self.network.join(", ")
                },
            ),
            ("Files".into(), format!("hash {}", &self.hash[..12])),
        ];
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
    let files = read_files(&source)?;
    let _ = std::fs::remove_dir_all(into);
    std::fs::create_dir_all(into)?;
    for (rel, bytes, exec) in &files {
        let path = into.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if *exec { 0o755 } else { 0o644 };
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
        }
    }
    let checked = check(&files)?;
    Ok(Some(Kit {
        source,
        staged: into.to_path_buf(),
        hash: hash(&files),
        name: checked.name,
        tools: checked.tools,
        guidance: checked.guidance,
        network: checked.network,
    }))
}

type Files = Vec<(String, Vec<u8>, bool)>;

/// Every file under `dir`, by relative path: plain files only, within
/// bounds.
fn read_files(dir: &Path) -> anyhow::Result<Files> {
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
                anyhow::bail!("{DIR}/{shown} is a link; a kit can only hold plain files");
            }
            if kind.is_dir() {
                stack.push(rel);
                continue;
            }
            if !kind.is_file() {
                anyhow::bail!("{DIR}/{shown} isn't a plain file");
            }
            let meta = e.metadata()?;
            total += meta.len();
            if out.len() >= MAX_FILES || total > MAX_BYTES {
                anyhow::bail!(
                    "{DIR} is too big for a kit (at most {MAX_FILES} files, {} MB)",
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
                .ok_or_else(|| anyhow::anyhow!("{DIR} has a file name that isn't text"))?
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
}

/// Find the descriptor and check it's a kit hex can hand to sbx: a v3
/// mixin with only tools, guidance and exact network rules.
fn check(files: &Files) -> anyhow::Result<Checked> {
    let descriptors: Vec<_> = files
        .iter()
        .filter(|(rel, ..)| !rel.contains('/') && (rel.ends_with(".yaml") || rel.ends_with(".yml")))
        .collect();
    let [(rel, bytes, _)] = descriptors.as_slice() else {
        anyhow::bail!(
            "{DIR} needs exactly one kit descriptor (a .yaml file) at its top; it has {}",
            descriptors.len()
        );
    };
    let text = std::str::from_utf8(bytes)?;
    let v: Value = serde_yaml_ng::from_str(text)
        .map_err(|e| anyhow::anyhow!("{DIR}/{rel} isn't valid YAML: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("{DIR}/{rel} isn't a kit descriptor"))?;
    for key in obj.keys() {
        if !FIELDS.contains(&key.as_str()) {
            anyhow::bail!("hex doesn't support `{key}` in a project kit yet");
        }
    }
    if obj.get("schemaVersion").and_then(as_text).as_deref() != Some("3") {
        anyhow::bail!("{DIR}/{rel}: hex supports kits with schemaVersion \"3\"");
    }
    if obj.get("kind").and_then(Value::as_str) != Some("mixin") {
        anyhow::bail!("{DIR}/{rel}: a project kit is a mixin (`kind: mixin`) over the agent's kit");
    }
    if let Some(d) = obj.get("dockerfile") {
        let d = d.as_str().unwrap_or_default();
        let inside = Path::new(d)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
        if !inside || !files.iter().any(|(r, ..)| r == d) {
            anyhow::bail!("{DIR}/{rel}: its dockerfile must be a file in {DIR}");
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
    let mut guidance = None;
    for cap in obj
        .get("capabilities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = cap["type"].as_str().unwrap_or_default();
        let config = &cap["config"];
        if kind == NETWORK {
            network.extend(network_rules(config)?);
        } else if CONTEXT.contains(&kind) {
            for key in config.as_object().into_iter().flat_map(|o| o.keys()) {
                // Body only: where it lands is the agent's, not the kit's.
                if !["content", "delivery", "<<"].contains(&key.as_str()) {
                    anyhow::bail!(
                        "hex doesn't let a project kit set `{key}` in its agent guidance"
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
                "hex doesn't support the `{kind}` capability in a project kit yet (it supports tools, agent guidance and exact network rules)"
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
    })
}

/// `runtime.allow` as exact `host:port` rules; nothing wider.
fn network_rules(config: &Value) -> anyhow::Result<Vec<String>> {
    let obj = config.as_object().cloned().unwrap_or_default();
    for key in obj.keys() {
        if key != "runtime" {
            anyhow::bail!("hex supports only `runtime` network rules in a project kit");
        }
    }
    let runtime = obj.get("runtime").cloned().unwrap_or(Value::Null);
    for key in runtime.as_object().into_iter().flat_map(|o| o.keys()) {
        if key != "allow" {
            anyhow::bail!("hex supports only `allow` network rules in a project kit");
        }
    }
    let mut out = Vec::new();
    for rule in runtime["allow"].as_array().into_iter().flatten() {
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
                "network rule {rule:?}: hex supports exact `host:port` rules in a project kit, no wildcards"
            );
        }
        out.push(rule.to_owned());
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
/// (the org's, then the project's).
pub fn instructions(org: Option<&OrgApplied>, applied: Option<&Applied>) -> Option<String> {
    let none = Applied::default();
    let applied = applied.unwrap_or(&none);
    let org_guidance = org.and_then(|o| o.guidance.as_deref());
    if applied.tools.is_empty() && applied.guidance.is_none() && org_guidance.is_none() {
        return None;
    }
    let mut text = String::from("\n## This project's tools\n\n");
    if let Some(g) = org_guidance {
        text.push_str(g);
        text.push_str("\n\n");
    }
    if !applied.tools.is_empty() {
        let shown: Vec<String> = applied.tools.iter().map(|t| t.replace('@', " ")).collect();
        text.push_str(&format!(
            "Already installed by the project's sandbox kit: {}. Use them; don't install them again.\n",
            shown.join(", ")
        ));
    }
    if let Some(g) = &applied.guidance {
        text.push('\n');
        text.push_str(g);
        text.push('\n');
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
        let text = instructions(None, Some(&k.applied())).unwrap();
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
                "{base}capabilities:\n  - type: com.docker.sandbox/lifecycle@1\n    config: {{}}\n"
            ),
            "lifecycle@1",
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
