//! The instructions every OpenCode session adroit drives is told, written
//! into adroit's state folder, as OpenCode takes instructions from files
//! alone.

use std::path::{Path, PathBuf};

use adroit_model::Agent;

use crate::integration::write_whole;

/// adroit's own folder for this instance's OpenCode.
pub(super) fn instance_dir() -> PathBuf {
    crate::integration::instance_dir(Agent::OpenCode)
}

/// Write `instructions` into `dir` as a file OpenCode reads them from, named
/// by what it holds so that sessions told alike share one: its path.
pub(super) fn instructions(dir: &Path, instructions: &str) -> std::io::Result<PathBuf> {
    let dir = dir.join("instructions");
    std::fs::create_dir_all(&dir)?;
    // FNV-1a, which names the same text alike in every build.
    let hash = instructions
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    let path = dir.join(format!("{hash:016x}.md"));
    write_whole(&path, instructions)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_told_alike_are_kept_in_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let one = instructions(dir.path(), "be brief").unwrap();
        assert_eq!(std::fs::read_to_string(&one).unwrap(), "be brief");
        assert_eq!(instructions(dir.path(), "be brief").unwrap(), one);
        assert_ne!(instructions(dir.path(), "be kind").unwrap(), one);
    }
}
