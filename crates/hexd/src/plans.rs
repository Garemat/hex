//! Plans saved by agents through `save_plan`: written to `PLAN.md` in the
//! session's folder (for the next session to build from), with every
//! revision kept in hex's state folder so a build can start from a chosen
//! one.

use std::path::{Path, PathBuf};

fn key(folder: &Path) -> String {
    folder
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Where revisions of `folder`'s plan are kept, under `state`: keyed by
/// the folder's real path, so `/home/me/x` and `/var/home/me/x` (a link,
/// as on Fedora Atomic) are the same plan. Revisions kept under another
/// spelling of the path, by older builds, are moved over.
fn revisions_dir(state: &Path, folder: &Path) -> PathBuf {
    let real = dunce::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    let dir = state.join("plans").join(key(&real));
    if !dir.exists() && real != folder {
        let old = state.join("plans").join(key(folder));
        if old.is_dir() && std::fs::rename(&old, &dir).is_err() {
            return old;
        }
    }
    dir
}

/// The folder where hex keeps `folder`'s plan revisions and ledger.
pub fn dir_for(folder: &Path) -> Option<PathBuf> {
    Some(revisions_dir(&crate::workspace::state_dir()?, folder))
}

/// The newest saved revision of `folder`'s plan: (number, text).
pub fn latest(folder: &Path) -> Option<(u32, String)> {
    latest_in(&crate::workspace::state_dir()?, folder)
}

fn latest_in(state: &Path, folder: &Path) -> Option<(u32, String)> {
    let dir = revisions_dir(state, folder);
    let n = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            e.file_name()
                .to_str()?
                .strip_suffix(".md")?
                .parse::<u32>()
                .ok()
        })
        .max()?;
    Some((
        n,
        std::fs::read_to_string(dir.join(format!("{n}.md"))).ok()?,
    ))
}

/// Every saved revision of `folder`'s plan, oldest first.
pub fn revisions(folder: &Path) -> Vec<hex_protocol::PlanRevision> {
    crate::workspace::state_dir()
        .map(|s| revisions_in(&s, folder))
        .unwrap_or_default()
}

fn revisions_in(state: &Path, folder: &Path) -> Vec<hex_protocol::PlanRevision> {
    let dir = revisions_dir(state, folder);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<hex_protocol::PlanRevision> = entries
        .flatten()
        .filter_map(|e| {
            let n = e
                .file_name()
                .to_str()?
                .strip_suffix(".md")?
                .parse::<u32>()
                .ok()?;
            let saved_ms = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis() as u64);
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            let title = text
                .lines()
                .map(|l| l.trim_start_matches('#').trim())
                .find(|l| !l.is_empty())
                .unwrap_or("")
                .chars()
                .take(80)
                .collect();
            Some(hex_protocol::PlanRevision {
                n,
                saved_ms,
                title,
                reviewed: dir.join(format!("review-{n}.txt")).exists(),
                kind: std::fs::read_to_string(dir.join(format!("kind-{n}.txt")))
                    .ok()
                    .map(|k| k.trim().to_owned())
                    .filter(|k| !k.is_empty()),
            })
        })
        .collect();
    out.sort_by_key(|r| r.n);
    out
}

/// The text of revision `n`.
pub fn revision(folder: &Path, n: u32) -> Option<String> {
    let dir = revisions_dir(&crate::workspace::state_dir()?, folder);
    std::fs::read_to_string(dir.join(format!("{n}.md"))).ok()
}

/// The second opinion already given on revision `n`, if any (one per revision).
pub fn review(folder: &Path, n: u32) -> Option<String> {
    let dir = revisions_dir(&crate::workspace::state_dir()?, folder);
    std::fs::read_to_string(dir.join(format!("review-{n}.txt"))).ok()
}

/// Keep the second opinion on revision `n`.
pub fn save_review(folder: &Path, n: u32, text: &str) -> anyhow::Result<()> {
    let Some(state) = crate::workspace::state_dir() else {
        return Ok(());
    };
    let dir = revisions_dir(&state, folder);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(format!("review-{n}.txt")), text)?;
    Ok(())
}

/// A plan's branch: `<kind>/<its title, kebab-cased>`, `feat` when its
/// planner didn't say (as the app's `planBranch`).
pub fn branch_for(title: &str, kind: Option<&str>) -> String {
    let kind = kind
        .filter(|k| hex_protocol::PLAN_KINDS.contains(k))
        .unwrap_or("feat");
    let lower = title.to_lowercase();
    let mut rest = lower.trim();
    for prefix in ["implementation plan", "plan"] {
        if let Some(r) = rest.strip_prefix(prefix) {
            let r = r.trim_start();
            if let Some(r) = r.strip_prefix([':', '-', '–', '—']) {
                rest = r;
                break;
            }
        }
    }
    let words = rest
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty());
    let mut slug = String::new();
    for w in words {
        let next = if slug.is_empty() {
            w.to_owned()
        } else {
            format!("{slug}-{w}")
        };
        if next.len() > 40 {
            break;
        }
        slug = next;
    }
    if slug.is_empty() {
        slug = "plan".into();
    }
    format!("{kind}/{slug}")
}

/// Keep what kind of change revision `n` plans (one of `PLAN_KINDS`).
pub fn save_kind(folder: &Path, n: u32, kind: &str) -> anyhow::Result<()> {
    let Some(state) = crate::workspace::state_dir() else {
        return Ok(());
    };
    let dir = revisions_dir(&state, folder);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(format!("kind-{n}.txt")), kind)?;
    Ok(())
}

/// The kind of change revision `n` plans, if its planner said.
pub fn kind(folder: &Path, n: u32) -> Option<String> {
    let dir = revisions_dir(&crate::workspace::state_dir()?, folder);
    std::fs::read_to_string(dir.join(format!("kind-{n}.txt")))
        .ok()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
}

/// Save `plan` as `folder/PLAN.md` and as a new revision; returns its number.
pub fn save(folder: &Path, plan: &str) -> anyhow::Result<u32> {
    save_in(crate::workspace::state_dir().as_deref(), folder, plan)
}

fn save_in(state: Option<&Path>, folder: &Path, plan: &str) -> anyhow::Result<u32> {
    let text = format!("{}\n", plan.trim_end());
    let revision = match state.map(|s| revisions_dir(s, folder)) {
        Some(dir) => {
            std::fs::create_dir_all(&dir)?;
            let latest = std::fs::read_dir(&dir)?
                .flatten()
                .filter_map(|e| {
                    e.file_name()
                        .to_str()?
                        .strip_suffix(".md")?
                        .parse::<u32>()
                        .ok()
                })
                .max()
                .unwrap_or(0);
            std::fs::write(dir.join(format!("{}.md", latest + 1)), &text)?;
            latest + 1
        }
        None => 1,
    };
    let tmp = folder.join(".PLAN.md.hex-tmp");
    std::fs::write(&tmp, &text)?;
    std::fs::rename(&tmp, folder.join("PLAN.md"))?;
    Ok(revision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plans_branch_is_its_kind_and_title() {
        assert_eq!(
            branch_for("Cache timer reset", Some("fix")),
            "fix/cache-timer-reset"
        );
        assert_eq!(
            branch_for("Plan: Sandbox kits for Node", None),
            "feat/sandbox-kits-for-node"
        );
        assert_eq!(
            branch_for(
                "Rework the cast dialog — tabs, keyboard & picker",
                Some("refactor")
            ),
            "refactor/rework-the-cast-dialog-tabs-keyboard"
        );
        assert_eq!(branch_for("", Some("docs")), "docs/plan");
        assert_eq!(branch_for("Thing", Some("nonsense")), "feat/thing");
    }

    #[test]
    fn a_revision_keeps_its_kind() {
        let state = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let n = save_in(Some(state.path()), folder.path(), "# Fix the timer\n").unwrap();
        let dir = revisions_dir(state.path(), folder.path());
        std::fs::write(dir.join(format!("kind-{n}.txt")), "fix\n").unwrap();
        let revs = revisions_in(state.path(), folder.path());
        assert_eq!(revs[0].kind.as_deref(), Some("fix"));
        assert_eq!(revs[0].title, "Fix the timer");
        save_in(Some(state.path()), folder.path(), "# Again\n").unwrap();
        assert_eq!(revisions_in(state.path(), folder.path())[1].kind, None);
    }

    #[test]
    fn plans_are_written_and_numbered() {
        let state = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let save = |plan| save_in(Some(state.path()), folder.path(), plan);
        assert_eq!(save("# Plan\n\nv1").unwrap(), 1);
        assert_eq!(save("# Plan\n\nv2\n\n").unwrap(), 2);
        assert_eq!(
            std::fs::read_to_string(folder.path().join("PLAN.md")).unwrap(),
            "# Plan\n\nv2\n"
        );
        let dir = revisions_dir(state.path(), folder.path());
        assert_eq!(
            latest_in(state.path(), folder.path()).unwrap(),
            (2, "# Plan\n\nv2\n".into())
        );
        // Another spelling of the same folder finds the same plan.
        #[cfg(unix)]
        {
            let link = state.path().join("link");
            std::os::unix::fs::symlink(folder.path(), &link).unwrap();
            assert_eq!(latest_in(state.path(), &link).unwrap().0, 2);
        }
        let list = revisions_in(state.path(), folder.path());
        assert_eq!(list.iter().map(|r| r.n).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(list[0].title, "Plan");
        assert!(!list[0].reviewed);
        assert!(
            std::fs::read_to_string(dir.join("1.md"))
                .unwrap()
                .contains("v1")
        );
    }
}
