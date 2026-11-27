//! Plans saved by agents through `save_plan`: written to `PLAN.md` in the
//! session's folder (for the next session to build from), with every
//! revision kept in hex's state folder so a build can start from a chosen
//! one.

use std::path::{Path, PathBuf};

/// Where revisions of `folder`'s plan are kept, under `state`.
fn revisions_dir(state: &Path, folder: &Path) -> PathBuf {
    let key: String = folder
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    state.join("plans").join(key)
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
        assert!(
            std::fs::read_to_string(dir.join("1.md"))
                .unwrap()
                .contains("v1")
        );
    }
}
