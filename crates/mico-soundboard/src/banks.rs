use super::{Error, Soundboard};
use mico_ipc::BoardEdit;

impl Soundboard {
    pub fn banks(&self) -> &[String] {
        &self.library.banks
    }

    pub(crate) fn require_bank(&self, bank: &str) -> Result<(), Error> {
        if bank.is_empty() || self.banks().iter().any(|b| b == bank) {
            Ok(())
        } else {
            Err(Error::BadRequest(format!("unknown bank '{bank}'")))
        }
    }

    pub fn edit_board(&mut self, edit: BoardEdit) -> Result<(), Error> {
        if !self.writable {
            return Err(Error::BadRequest("clip library is read-only".into()));
        }
        let mut next = self.library.clone();
        match edit {
            BoardEdit::Create { name } => {
                let name = name.trim();
                if name.is_empty()
                    || name.len() > 128
                    || name.chars().any(char::is_control)
                    || name.eq_ignore_ascii_case("Library")
                    || next.banks.iter().any(|b| b.eq_ignore_ascii_case(name))
                {
                    return Err(Error::BadRequest("choose a unique bank name".into()));
                }
                next.banks.push(name.into());
            }
            BoardEdit::Delete { bank } => {
                let index = next
                    .banks
                    .iter()
                    .position(|b| b == &bank)
                    .ok_or_else(|| Error::BadRequest("unknown or permanent bank".into()))?;
                next.banks.remove(index);
                for c in &mut next.clips {
                    if c.bank == bank {
                        c.bank.clear();
                    }
                }
            }
            BoardEdit::MoveBank { bank, before } => {
                let index = next
                    .banks
                    .iter()
                    .position(|b| b == &bank)
                    .ok_or_else(|| Error::BadRequest("unknown or permanent bank".into()))?;
                if before.as_ref() == Some(&bank) {
                    return Ok(());
                }
                next.banks.remove(index);
                let pos = match before {
                    Some(b) => next
                        .banks
                        .iter()
                        .position(|x| x == &b)
                        .ok_or_else(|| Error::BadRequest("target bank moved".into()))?,
                    None => next.banks.len(),
                };
                next.banks.insert(pos, bank);
            }
            BoardEdit::MovePad { clip, bank, before } => {
                self.require_bank(&bank)?;
                let pos = next
                    .clips
                    .iter()
                    .position(|c| c.id == clip)
                    .ok_or_else(|| Error::NotFound(clip.clone()))?;
                if before.as_ref() == Some(&clip) && next.clips[pos].bank == bank {
                    return Ok(());
                }
                let mut pad = next.clips.remove(pos);
                let dest = match before {
                    Some(target) => next
                        .clips
                        .iter()
                        .position(|c| c.id == target && c.bank == bank)
                        .ok_or_else(|| Error::BadRequest("target pad moved".into()))?,
                    None => next.clips.len(),
                };
                pad.bank = bank;
                next.clips.insert(dest, pad);
            }
            BoardEdit::MoveFavorite { clip, before } => {
                let mut order: Vec<(u32, String)> = next
                    .clips
                    .iter()
                    .filter_map(|c| Some((c.favorite?, c.id.clone())))
                    .collect();
                order.sort();
                let mut ids: Vec<String> = order.into_iter().map(|(_, id)| id).collect();
                let pos = ids
                    .iter()
                    .position(|c| *c == clip)
                    .ok_or_else(|| Error::BadRequest(format!("'{clip}' is not a favorite")))?;
                if before.as_ref() == Some(&clip) {
                    return Ok(());
                }
                let moved = ids.remove(pos);
                let dest = match before {
                    Some(target) => ids
                        .iter()
                        .position(|c| *c == target)
                        .ok_or_else(|| Error::BadRequest("target favorite moved".into()))?,
                    None => ids.len(),
                };
                ids.insert(dest, moved);
                for c in &mut next.clips {
                    c.favorite = ids.iter().position(|id| *id == c.id).map(|r| r as u32);
                }
            }
        }
        self.write_library(&next)
            .map_err(|e| Error::Internal(e.to_string()))?;
        self.library = next;
        Ok(())
    }
}
