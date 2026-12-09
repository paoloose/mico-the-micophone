//! The Windows output overrides to restore, even if the daemon exits unexpectedly.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputOverrides {
    pub multimedia: Option<String>,
    pub console: Option<String>,
}

impl OutputOverrides {
    pub fn both(endpoint: &str) -> Self {
        Self {
            multimedia: Some(endpoint.into()),
            console: Some(endpoint.into()),
        }
    }
}

pub struct Ledger {
    path: PathBuf,
    moved: BTreeMap<PathBuf, OutputOverrides>,
}

impl Ledger {
    pub fn load(path: PathBuf) -> io::Result<Self> {
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let mut moved = BTreeMap::new();
        for line in text.lines() {
            let mut fields = line.split('\t');
            let (Some(exe), Some(multimedia)) = (fields.next(), fields.next()) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid output override",
                ));
            };
            // Older daemons saved a single override and applied it to both roles.
            let console = fields.next().unwrap_or(multimedia);
            let endpoint = |id: &str| (!id.is_empty()).then(|| id.to_owned());
            moved.insert(
                PathBuf::from(exe),
                OutputOverrides {
                    multimedia: endpoint(multimedia),
                    console: endpoint(console),
                },
            );
        }
        Ok(Self { path, moved })
    }

    fn save(&self) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let temp = self.path.with_extension("tmp");
        let mut file = std::fs::File::create(&temp)?;
        for (exe, before) in &self.moved {
            writeln!(
                file,
                "{}\t{}\t{}",
                exe.display(),
                before.multimedia.as_deref().unwrap_or_default(),
                before.console.as_deref().unwrap_or_default(),
            )?;
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(temp, &self.path)
    }

    pub fn is_empty(&self) -> bool {
        self.moved.is_empty()
    }

    /// Write the recovery entry before making any changes to Windows' audio policy.
    pub fn remember(&mut self, exe: &Path, before: OutputOverrides) -> io::Result<()> {
        if self.moved.contains_key(exe) {
            return Ok(());
        }
        self.moved.insert(exe.to_owned(), before);
        if let Err(e) = self.save() {
            self.moved.remove(exe);
            return Err(e);
        }
        Ok(())
    }

    /// A failed restore leaves the original entry available to the next attempt.
    pub fn restore(
        &mut self,
        exe: &Path,
        apply: impl FnOnce(&OutputOverrides) -> io::Result<()>,
    ) -> io::Result<bool> {
        let Some(before) = self.moved.get(exe) else {
            return Ok(false);
        };
        apply(before)?;
        let before = self.moved.remove(exe).expect("entry was just read");
        if let Err(e) = self.save() {
            self.moved.insert(exe.to_owned(), before);
            return Err(e);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_restore_keeps_each_original_override_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moved.tsv");
        let exe = Path::new("player.exe");
        let before = OutputOverrides {
            multimedia: Some("headset".into()),
            console: None,
        };
        let mut ledger = Ledger::load(path.clone()).unwrap();
        ledger.remember(exe, before.clone()).unwrap();
        ledger.remember(exe, OutputOverrides::both("mico")).unwrap();
        assert!(
            ledger
                .restore(exe, |saved| {
                    assert_eq!(saved, &before);
                    Err(io::Error::other("the endpoint was unavailable"))
                })
                .is_err()
        );

        let mut after_restart = Ledger::load(path.clone()).unwrap();
        assert!(
            after_restart
                .restore(exe, |saved| {
                    assert_eq!(saved, &before);
                    Ok(())
                })
                .unwrap()
        );
        assert!(Ledger::load(path).unwrap().is_empty());
    }

    #[test]
    fn a_legacy_entry_is_restored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moved.tsv");
        std::fs::write(&path, "player.exe\theadset\n").unwrap();
        assert!(
            Ledger::load(path)
                .unwrap()
                .restore(Path::new("player.exe"), |saved| {
                    assert_eq!(saved, &OutputOverrides::both("headset"));
                    Ok(())
                })
                .unwrap()
        );
    }
}
