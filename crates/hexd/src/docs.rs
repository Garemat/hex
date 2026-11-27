//! Documents shown in doc panes: the plans and reviews agents write, which
//! the user reads and edits in hex. Only markdown files; saving a `PLAN.md`
//! makes a new plan revision, the same as an agent's `save_plan`.

use crate::plans;
use std::path::Path;

fn check(path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        path.is_absolute(),
        "{} isn't an absolute path",
        path.display()
    );
    anyhow::ensure!(
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md")),
        "only markdown documents open in a pane"
    );
    Ok(())
}

fn is_plan(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == "PLAN.md")
}

/// The text, and for a plan its current revision.
pub fn read(path: &Path) -> anyhow::Result<(String, Option<u32>)> {
    check(path)?;
    let text = std::fs::read_to_string(path)?;
    let revision = if is_plan(path) {
        path.parent().and_then(plans::latest).map(|(n, _)| n)
    } else {
        None
    };
    Ok((text, revision))
}

/// Save; returns the new revision for a plan.
pub fn write(path: &Path, text: &str) -> anyhow::Result<Option<u32>> {
    check(path)?;
    if is_plan(path) {
        let folder = path.parent().ok_or_else(|| anyhow::anyhow!("no folder"))?;
        return Ok(Some(plans::save(folder, text)?));
    }
    let tmp = path.with_extension("md.hex-tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_markdown_and_absolute() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(Path::new("notes.md")).is_err());
        assert!(write(&dir.path().join("x.sh"), "rm -rf").is_err());
        let review = dir.path().join("REVIEW.md");
        assert_eq!(write(&review, "ok\n").unwrap(), None);
        assert_eq!(read(&review).unwrap(), ("ok\n".into(), None));
    }
}
