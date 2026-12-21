//! The character-creator TUI (Ratatui) — the by-hand face of the crate.
//! All state lives in `Creator`; this file only renders and dispatches
//! keys. The preview pane is driven by the crate's own overlay Engine:
//! each frame it takes the engine's Place op for the preview layout and
//! draws the composed character inside that rect — the creator previews
//! through the exact machinery that ships the sprite.

use crate::creator::{Creator, Pane};
use crate::engine::{ClipAssets, Engine, EngineConfig};
use crate::frontend::Frontend;
use crate::layout::{AnchorSpec, CellRect, Layer, Layout, Path, SpriteInstance};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::Terminal;
use ratatui::layout::{Constraint, Direction, Layout as UiLayout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use std::collections::BTreeMap;
use std::io;
use std::time::Duration;

fn preview_engine(creator: &Creator, area: Rect) -> Option<Engine> {
    let ch = &creator.character;
    if ch.clips.is_empty() {
        return None;
    }
    let clip = &ch.clips[creator.selected_clip.min(ch.clips.len() - 1)];
    let mut assets = BTreeMap::new();
    assets.insert(
        clip.name.clone(),
        ClipAssets {
            strip: vec![0u8; 4096],
            frames: (0..clip.frames).map(|_| vec![0u8; 1024]).collect(),
        },
    );
    let mut ch2 = ch.clone();
    ch2.clips = vec![clip.clone()];
    let layout = Layout {
        viewport: CellRect {
            row: 0,
            col: 0,
            rows: area.height as i64,
            cols: area.width as i64,
        },
        origin_px: (0, 0),
        layers: vec![Layer {
            name: "preview".into(),
            z_base: 0,
            sprites: vec![SpriteInstance {
                id: "preview".into(),
                anchor: AnchorSpec {
                    viewport_point: crate::layout::AnchorPoint::Center,
                    sprite_point: crate::layout::AnchorPoint::Center,
                    offset_row: 0,
                    offset_col: 0,
                },
                size_cells: (6, 12),
                z: 0,
                path: Path::Fixed,
                clip_right: clip.name.clone(),
                clip_left: clip.name.clone(),
            }],
        }],
    };
    Engine::new(
        EngineConfig {
            frontend: Frontend::KittyGraphics,
            cell_px: (10, 20),
        },
        ch2,
        layout,
        assets,
    )
    .ok()
}

pub fn run(mut creator: Creator, export_path: Option<String>) -> io::Result<()> {
    crossterm::terminal::enable_raw_mode()?;
    let mut stdout = io::stdout();
    crossterm::execute!(stdout, crossterm::terminal::EnterAlternateScreen)?;
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let result = event_loop(&mut terminal, &mut creator, export_path);
    crossterm::terminal::disable_raw_mode()?;
    crossterm::execute!(
        terminal.backend_mut(),
        crossterm::terminal::LeaveAlternateScreen
    )?;
    result
}

fn event_loop(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
    creator: &mut Creator,
    export_path: Option<String>,
) -> io::Result<()> {
    let mut engine: Option<Engine> = None;
    loop {
        terminal.draw(|frame| {
            let area = frame.area();
            let rows = UiLayout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(10), Constraint::Length(3)])
                .split(area);
            let cols = UiLayout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(26), Constraint::Percentage(44), Constraint::Percentage(30)])
                .split(rows[0]);

            // Parts pane
            let mut lines: Vec<Line> = Vec::new();
            for (i, p) in creator.character.parts.iter().enumerate() {
                let marker = if i == creator.selected_part { ">" } else { " " };
                let vis = if p.visible { " " } else { "x" };
                lines.push(Line::from(format!(
                    "{marker}{vis} {:<12} at=({},{}) z={} c={}",
                    p.name, p.at.0, p.at.1, p.z, p.color
                )));
            }
            if lines.is_empty() {
                lines.push(Line::from("no parts — press i to import a 4x2 sheet"));
            }
            frame.render_widget(
                Paragraph::new(lines).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(format!("Parts [{}]", creator.character.name)),
                ),
                cols[0],
            );

            // Preview pane: engine-driven placement + composed parts
            let preview_block = Block::default().borders(Borders::ALL).title("Preview (overlay engine)");
            let inner = preview_block.inner(cols[1]);
            frame.render_widget(preview_block, cols[1]);
            if engine.is_none() {
                engine = preview_engine(creator, inner);
            }
            let mut frame_idx = 0usize;
            let mut place_rect: Option<CellRect> = None;
            if let Some(e) = engine.as_mut()
                && let Ok(stream) = e.tick(creator.tick) {
                    for op in &stream.ops {
                        if let crate::ops::Op::Place { rect, src_x_px, .. } = op {
                            place_rect = Some(*rect);
                            let clip = &creator.character.clips[creator.selected_clip.min(creator.character.clips.len() - 1)];
                            frame_idx = (src_x_px / clip.frame_px.0.max(1)) as usize;
                        }
                    }
                }
            if let Some(rect) = place_rect {
                let outfit = creator.character.outfits.get(creator.selected_outfit);
                let mut parts: Vec<_> = creator
                    .character
                    .parts
                    .iter()
                    .filter(|p| {
                        p.visible
                            && outfit
                                .map(|o| o.parts.is_empty() || o.parts.iter().any(|n| n == &p.name))
                                .unwrap_or(true)
                    })
                    .collect();
                parts.sort_by_key(|p| p.z);
                let buf = frame.buffer_mut();
                for p in parts {
                    let x = inner.x as i64 + rect.col + p.at.0 * 2;
                    let y = inner.y as i64 + rect.row + p.at.1;
                    if x >= inner.x as i64 && y >= inner.y as i64
                        && x < (inner.x + inner.width) as i64 && y < (inner.y + inner.height) as i64
                    {
                        let ci = outfit
                            .and_then(|o| o.swaps.get(&p.color).copied())
                            .unwrap_or(p.color);
                        let rgb = creator.character.palette.get(ci).copied().unwrap_or([255, 255, 255]);
                        let cell = &mut buf[(x as u16, y as u16)];
                        cell.set_symbol("██");
                        cell.set_fg(Color::Rgb(rgb[0], rgb[1], rgb[2]));
                    }
                }
                let label = format!(
                    "tick {} frame {} clip {}",
                    creator.tick,
                    frame_idx,
                    creator
                        .character
                        .clips
                        .get(creator.selected_clip)
                        .map(|c| c.name.as_str())
                        .unwrap_or("-")
                );
                frame.render_widget(Paragraph::new(label), Rect { x: inner.x, y: inner.y, width: inner.width, height: 1 });
            } else {
                frame.render_widget(Paragraph::new("no clip yet — press c to add one"), inner);
            }

            // Palette + outfits + clips pane
            let mut lines: Vec<Line> = Vec::new();
            lines.push(Line::from(Span::styled("Palette", Style::default().fg(Color::Yellow))));
            let mut spans: Vec<Span> = Vec::new();
            for (i, c) in creator.character.palette.iter().enumerate() {
                let marker = if i == creator.selected_color { ">" } else { " " };
                spans.push(Span::styled(
                    format!("{marker}██"),
                    Style::default().fg(Color::Rgb(c[0], c[1], c[2])),
                ));
                if i % 8 == 7 {
                    lines.push(Line::from(std::mem::take(&mut spans)));
                }
            }
            if !spans.is_empty() {
                lines.push(Line::from(spans));
            }
            lines.push(Line::from(format!(
                "selected colour {} = {:?}",
                creator.selected_color,
                creator.character.palette.get(creator.selected_color)
            )));
            lines.push(Line::from(Span::styled("Outfits", Style::default().fg(Color::Yellow))));
            for (i, o) in creator.character.outfits.iter().enumerate() {
                let marker = if i == creator.selected_outfit { ">" } else { " " };
                lines.push(Line::from(format!(
                    "{marker} {} ({} parts, {} swaps)",
                    o.name,
                    if o.parts.is_empty() { creator.character.parts.len() } else { o.parts.len() },
                    o.swaps.len()
                )));
            }
            lines.push(Line::from(Span::styled("Clips", Style::default().fg(Color::Yellow))));
            for (i, c) in creator.character.clips.iter().enumerate() {
                let marker = if i == creator.selected_clip { ">" } else { " " };
                let keys: usize = c.layers.iter().map(|l| l.keys.len()).sum();
                lines.push(Line::from(format!(
                    "{marker} {} ({} frames @ {}ms, {} keys)",
                    c.name, c.frames, c.frame_ms, keys
                )));
            }
            frame.render_widget(
                Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title("Palette / Outfits / Clips")),
                cols[2],
            );

            // Status / help
            let pane_name = match creator.pane {
                Pane::Parts => "parts",
                Pane::Palette => "palette",
                Pane::Clips => "clips",
            };
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(format!("[{pane_name}] {}", creator.message)),
                    Line::from(
                        "Tab pane · ↑↓ select · ←→ nudge/select · +- z · v visible · o outfit · O new outfit · s swap · \
                         i import 4x2 · c clip · k keyframe · space play · e export · q quit",
                    ),
                ])
                .block(Block::default().borders(Borders::ALL).title("Creator")),
                rows[1],
            );
        })?;

        if event::poll(Duration::from_millis(50))?
            && let Event::Key(key) = event::read()?
        {
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                KeyCode::Char('q') => return Ok(()),
                KeyCode::Tab => {
                    creator.pane = match creator.pane {
                        Pane::Parts => Pane::Palette,
                        Pane::Palette => Pane::Clips,
                        Pane::Clips => Pane::Parts,
                    };
                }
                KeyCode::Char(' ') => creator.playing = !creator.playing,
                KeyCode::Char('i') => {
                    creator.import_sheet(4, 2);
                    engine = None;
                }
                KeyCode::Char('c') => {
                    let n = creator.character.clips.len();
                    creator.add_clip(&format!("clip_{n}"), 8, "filmstrip.png");
                    engine = None;
                }
                KeyCode::Char('k') => creator.add_keyframe(),
                KeyCode::Char('v') => creator.toggle_part_visible(),
                KeyCode::Char('o') => creator.toggle_part_in_outfit(),
                KeyCode::Char('O') => {
                    let n = creator.character.outfits.len();
                    creator.add_outfit(&format!("outfit_{n}"));
                }
                KeyCode::Char('s') => creator.set_swap(4),
                KeyCode::Char('e') => match creator.export() {
                    Ok(text) => {
                        let path = export_path.clone().unwrap_or_else(|| {
                            format!("{}.sprite-character.json", creator.character.name)
                        });
                        match std::fs::write(&path, &text) {
                            Ok(()) => {
                                creator.message = format!(
                                    "exported {path} (freeze {})",
                                    crate::model::verify_freeze(&text).unwrap_or_default()
                                );
                            }
                            Err(e) => creator.message = format!("export failed: {e}"),
                        }
                    }
                    Err(errors) => creator.message = format!("invalid: {}", errors.join("; ")),
                },
                KeyCode::Up => match creator.pane {
                    Pane::Parts => creator.select_part(-1),
                    Pane::Palette => creator.select_color(-8),
                    Pane::Clips => {
                        creator.selected_clip = creator.selected_clip.saturating_sub(1);
                        engine = None;
                    }
                },
                KeyCode::Down => match creator.pane {
                    Pane::Parts => creator.select_part(1),
                    Pane::Palette => creator.select_color(8),
                    Pane::Clips => {
                        if creator.selected_clip + 1 < creator.character.clips.len() {
                            creator.selected_clip += 1;
                        }
                        engine = None;
                    }
                },
                KeyCode::Left => match creator.pane {
                    Pane::Parts => creator.nudge_part(-1, 0),
                    Pane::Palette => creator.select_color(-1),
                    Pane::Clips => creator.nudge_pivot(-4, 0),
                },
                KeyCode::Right => match creator.pane {
                    Pane::Parts => creator.nudge_part(1, 0),
                    Pane::Palette => creator.select_color(1),
                    Pane::Clips => creator.nudge_pivot(4, 0),
                },
                KeyCode::Char('+') => creator.adjust_z(1),
                KeyCode::Char('-') => creator.adjust_z(-1),
                KeyCode::Char('r') => creator.adjust_palette(0, 8),
                KeyCode::Char('R') => creator.adjust_palette(0, -8),
                KeyCode::Char('g') => creator.adjust_palette(1, 8),
                KeyCode::Char('G') => creator.adjust_palette(1, -8),
                KeyCode::Char('b') => creator.adjust_palette(2, 8),
                KeyCode::Char('B') => creator.adjust_palette(2, -8),
                _ => {}
            }
        }
        creator.advance_tick(1);
        if creator.playing {
            // playback clock: one preview frame per loop at ~20fps wall;
            // the tick itself is the deterministic unit.
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}
