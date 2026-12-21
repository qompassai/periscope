//! The character creator's state machine — the testable core under the
//! Ratatui surface. Every TUI key dispatches to a method here, so the
//! full build-a-character loop (import sheet -> assemble rig -> palette
//! -> outfit -> keyframes -> export) is gate-testable headlessly by
//! driving this struct exactly as the TUI does.

use crate::model::{Character, Clip, ClipLayer, Outfit, Part};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Parts,
    Palette,
    Clips,
}

#[derive(Debug, Clone)]
pub struct Creator {
    pub character: Character,
    pub pane: Pane,
    pub selected_part: usize,
    pub selected_color: usize,
    pub selected_outfit: usize,
    pub selected_clip: usize,
    pub playing: bool,
    pub tick: u64,
    pub message: String,
}

impl Creator {
    pub fn new(character: Character) -> Self {
        Creator {
            character,
            pane: Pane::Parts,
            selected_part: 0,
            selected_color: 0,
            selected_outfit: 0,
            selected_clip: 0,
            playing: false,
            tick: 0,
            message: "creator ready".into(),
        }
    }

    /// Import/browse a part sheet: a grid of cells becomes named parts
    /// (`part_00` ...), laid out in reading order at their sheet cells.
    /// Sheets themselves come from the estate's generation/sheet
    /// tooling (sheet-forge); the creator imports, it does not paint.
    pub fn import_sheet(&mut self, cols: u32, rows: u32) {
        for r in 0..rows {
            for c in 0..cols {
                let idx = self.character.parts.len();
                self.character.parts.push(Part {
                    name: format!("part_{idx:02}"),
                    cell: (c as i64, r as i64),
                    at: (c as i64, r as i64),
                    pivot: (
                        (self.character.cell_px.0 / 2) as i64,
                        (self.character.cell_px.1 / 2) as i64,
                    ),
                    z: idx as i64,
                    color: idx % self.character.palette.len().max(1),
                    visible: true,
                    parent: None,
                });
            }
        }
        self.message = format!("imported {}x{} sheet: {} parts", cols, rows, cols * rows);
    }

    pub fn rename_selected(&mut self, name: &str) {
        if let Some(p) = self.character.parts.get_mut(self.selected_part) {
            p.name = name.to_string();
            self.message = format!("part renamed to {name}");
        }
    }

    pub fn select_part(&mut self, delta: i64) {
        let n = self.character.parts.len() as i64;
        if n > 0 {
            self.selected_part = (self.selected_part as i64 + delta).rem_euclid(n) as usize;
        }
    }

    /// Nudge the selected part's composed position (cells).
    pub fn nudge_part(&mut self, dx: i64, dy: i64) {
        if let Some(p) = self.character.parts.get_mut(self.selected_part) {
            p.at.0 += dx;
            p.at.1 += dy;
            self.message = format!("{} at ({},{})", p.name, p.at.0, p.at.1);
        }
    }

    /// Nudge the selected part's pivot (pixels).
    pub fn nudge_pivot(&mut self, dx: i64, dy: i64) {
        if let Some(p) = self.character.parts.get_mut(self.selected_part) {
            p.pivot.0 += dx;
            p.pivot.1 += dy;
        }
    }

    pub fn adjust_z(&mut self, delta: i64) {
        if let Some(p) = self.character.parts.get_mut(self.selected_part) {
            p.z += delta;
            self.message = format!("{} z={}", p.name, p.z);
        }
    }

    pub fn toggle_part_visible(&mut self) {
        if let Some(p) = self.character.parts.get_mut(self.selected_part) {
            p.visible = !p.visible;
        }
    }

    /// Toggle the selected part in the selected outfit's part list
    /// (empty list = all parts; toggling materialises the list first).
    pub fn toggle_part_in_outfit(&mut self) {
        let Some(part) = self.character.parts.get(self.selected_part).cloned() else {
            return;
        };
        let outfit = &mut self.character.outfits[self.selected_outfit];
        if outfit.parts.is_empty() {
            outfit.parts = self
                .character
                .parts
                .iter()
                .map(|p| p.name.clone())
                .collect();
        }
        if let Some(pos) = outfit.parts.iter().position(|n| *n == part.name) {
            outfit.parts.remove(pos);
            self.message = format!("{} removed from outfit {}", part.name, outfit.name);
        } else {
            outfit.parts.push(part.name.clone());
            self.message = format!("{} added to outfit {}", part.name, outfit.name);
        }
    }

    pub fn add_outfit(&mut self, name: &str) {
        self.character.outfits.push(Outfit {
            name: name.to_string(),
            parts: Vec::new(),
            swaps: BTreeMap::new(),
        });
        self.selected_outfit = self.character.outfits.len() - 1;
        self.message = format!("outfit {name} added");
    }

    pub fn select_color(&mut self, delta: i64) {
        let n = self.character.palette.len() as i64;
        if n > 0 {
            self.selected_color = (self.selected_color as i64 + delta).rem_euclid(n) as usize;
        }
    }

    /// Adjust one channel of the selected palette entry (clamped).
    pub fn adjust_palette(&mut self, channel: usize, delta: i64) {
        if let Some(c) = self.character.palette.get_mut(self.selected_color)
            && channel < 3
        {
            c[channel] = (c[channel] as i64 + delta).clamp(0, 255) as u8;
            self.message = format!("palette[{}] = {:?}", self.selected_color, c);
        }
    }

    /// Set a palette swap on the selected outfit: selected entry swaps
    /// to the entry `steps` positions later.
    pub fn set_swap(&mut self, steps: usize) {
        let n = self.character.palette.len();
        if n == 0 {
            return;
        }
        let to = (self.selected_color + steps) % n;
        self.character.outfits[self.selected_outfit]
            .swaps
            .insert(self.selected_color, to);
        self.message = format!("outfit swap {} -> {}", self.selected_color, to);
    }

    pub fn add_clip(&mut self, name: &str, frames: u32, strip_file: &str) {
        self.character.clips.push(Clip::new(
            name,
            100,
            frames,
            strip_file,
            self.character.canvas_px,
            vec![ClipLayer::step("absolute", Vec::new())],
        ));
        self.selected_clip = self.character.clips.len() - 1;
        self.message = format!("clip {name} added");
    }

    /// Record a keyframe at the current tick on the selected clip's
    /// first layer: the current composed offsets of all parts relative
    /// to their sheet cells.
    pub fn add_keyframe(&mut self) {
        let tick = self.tick;
        let keys: BTreeMap<String, crate::model::PartKey> = self
            .character
            .parts
            .iter()
            .map(|p| {
                (
                    p.name.clone(),
                    crate::model::PartKey::Offset(p.at.0 - p.cell.0, p.at.1 - p.cell.1),
                )
            })
            .collect();
        if let Some(clip) = self.character.clips.get_mut(self.selected_clip) {
            if clip.layers.is_empty() {
                clip.layers.push(ClipLayer::step("absolute", Vec::new()));
            }
            let layer = &mut clip.layers[0];
            layer.keys.retain(|(t, _)| *t != tick);
            layer.keys.push((tick, keys));
            layer.keys.sort_by_key(|(t, _)| *t);
            self.message = format!("keyframe at tick {tick} on {}", clip.name);
        } else {
            self.message = "no clip selected: add a clip first (c)".into();
        }
    }

    pub fn advance_tick(&mut self, n: u64) {
        if self.playing {
            self.tick += n;
        }
    }

    /// Export the frozen document (the runtime's input — same artefact).
    pub fn export(&self) -> Result<String, Vec<String>> {
        self.character.validate()?;
        Ok(self.character.export())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_creator_loop_builds_and_exports() {
        let mut c = Creator::new(Character::new("gate-girl"));
        c.import_sheet(4, 2);
        assert_eq!(c.character.parts.len(), 8);
        c.rename_selected("hair_front");
        c.select_part(1);
        c.rename_selected("body");
        c.nudge_part(0, 1);
        c.adjust_z(2);
        c.select_color(3);
        c.adjust_palette(0, 16);
        c.add_outfit("alt");
        c.toggle_part_in_outfit();
        c.set_swap(4);
        c.add_clip("walk_r", 8, "filmstrip_r.png");
        c.playing = true;
        c.advance_tick(4);
        c.add_keyframe();
        let a = c.export().unwrap();
        let b = c.export().unwrap();
        assert_eq!(a, b, "twin export must be byte-identical");
        assert!(crate::model::verify_freeze(&a).is_ok());
        let back = Character::from_json(&crate::json::parse(&a).unwrap()).unwrap();
        assert_eq!(back.parts.len(), 8);
        assert_eq!(back.clips[0].layers[0].keys.len(), 1);
    }
}
