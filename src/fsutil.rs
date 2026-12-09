use std::{fs, path::Path};

use anyhow::Result;

pub fn replace(source: &Path, target: &Path) -> Result<()> {
    // std::fs::rename also replaces existing files on Windows. Do not move
    // the original out of the way: a failed restore would lose the only copy.
    fs::rename(source, target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_preserves_target_on_failure_and_overwrites_on_success() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("output.epub");
        let source = dir.path().join("pending.epub");
        fs::write(&target, b"original").unwrap();
        assert!(replace(&source, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        fs::write(&source, b"translated").unwrap();
        replace(&source, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"translated");
        assert!(!source.exists());
    }
}
