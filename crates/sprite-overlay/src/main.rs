//! sprite-overlay CLI — the surgical face of the crate.
//!
//! Subcommands:
//!   plan    --spec <sprite-character/1> --frontend kitty|ghostty|foot-sixel --ticks N
//!           Print the deterministic op stream for a demo layout + its hash.
//!   check   --spec <file>   Validate a frozen document + verify its freeze.
//!   export  --spec <file>   Re-export a character document (canonical+frozen),
//!           or with --clip-spec emit the sprite-clip/1 for the surface driver.
//!   detect                  Probe this host and print the front-end decision.
//!   play    --spec <file> --tty <path> [--anchor-file F] [--seconds N] [--log F]
//!           The runtime: emit wire bytes to a terminal tty, placement-only
//!           after transmit-once, anchor from the bridge's anchor file.
//!   bake    --spec <file> [--clip NAME] [--flip-from CLIP] [--out DIR]
//!           Compile rig clips (sprite-character/2 hermite layers) into
//!           dense frame PNGs + filmstrips with the fractional evaluator
//!           and the part compositor. Prints per-clip frame/strip hashes.
//!           A clip carrying an explicit `fps` bakes its *presented*
//!           frames (30 Hz under the 60 Hz stepping clock — a 60 fps
//!           clip bakes half-frame phases); other clips bake whole
//!           frames as before. --flip-from bakes the named clip's rig
//!           mirrored — the direction mirror, a frozen-form equivalent
//!           of the opposite-direction clip (the runtime flipY
//!           post-pass is the clip flag `flip_y`, a different axis and
//!           stage: EVALUATOR-SPEC D-08).
//!   traj    --spec <file> --clip NAME [--stepped] [--samples-per-frame N]
//!           Print per-frame joint trajectories (CSV) from the evaluator:
//!           each part's pivot and distal point per baked frame. The
//!           --stepped arm holds the same keys (the flipbook contrast);
//!           --samples-per-frame subdivides each frame fractionally.
//!   tui     [--character <file>] [--export <path>]   The character creator.

use sprite_overlay::backend::render_op;
use sprite_overlay::creator::Creator;
use sprite_overlay::engine::{ClipAssets, Engine, EngineConfig};
use sprite_overlay::frontend::{Decision, Frontend, Probe, Strategy, detect, strategy_for};
use sprite_overlay::json;
use sprite_overlay::layout::{
    AnchorSpec, CellRect, Layer, Layout, Path as LayoutPath, SpriteInstance,
};
use sprite_overlay::model::{Character, verify_freeze};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

fn arg(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn frontend_arg(args: &[String]) -> Result<Frontend, String> {
    match arg(args, "--frontend").as_deref() {
        Some("kitty") | Some("ghostty") | Some("kitty-graphics") => Ok(Frontend::KittyGraphics),
        Some("foot-sixel") | Some("foot") | Some("sixel") => Ok(Frontend::Sixel),
        Some(other) => Err(format!("unknown --frontend {other}")),
        None => Ok(Frontend::KittyGraphics),
    }
}

fn load_character(path: &str) -> Result<(Character, PathBuf), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {path}: {e}"))?;
    let doc = json::parse(&text)?;
    let ch = Character::from_json(&doc)?;
    let dir = Path::new(path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    Ok((ch, dir))
}

/// Load clip assets from the spec directory. Strip = the clip's
/// `strip_file`. Frames = `<clip>_f<i>.png` files when present (the real
/// frame-set); otherwise, for planning only, the strip bytes are split
/// into equal size-model chunks (marked synthetic by the caller).
fn load_assets(
    ch: &Character,
    dir: &Path,
    synthetic_ok: bool,
) -> Result<BTreeMap<String, ClipAssets>, String> {
    let mut map = BTreeMap::new();
    for clip in &ch.clips {
        let strip_path = dir.join(&clip.strip_file);
        let strip = std::fs::read(&strip_path)
            .map_err(|e| format!("read {}: {e}", strip_path.display()))?;
        let mut frames = Vec::new();
        let mut have_real = true;
        for i in 0..clip.frames {
            let fp = dir.join(format!("{}_f{i}.png", clip.name));
            match std::fs::read(&fp) {
                Ok(bytes) => frames.push(bytes),
                Err(_) => {
                    have_real = false;
                    break;
                }
            }
        }
        if !have_real {
            if !synthetic_ok {
                return Err(format!(
                    "clip '{}': frame-set files {}_f<i>.png not found (needed for this front-end)",
                    clip.name, clip.name
                ));
            }
            let n = clip.frames.max(1) as usize;
            let chunk = strip.len().div_ceil(n);
            frames = strip.chunks(chunk).map(|c| c.to_vec()).collect();
            while frames.len() < n {
                frames.push(Vec::new());
            }
        }
        map.insert(clip.name.clone(), ClipAssets { strip, frames });
    }
    Ok(map)
}

fn demo_layout(ch: &Character, rows: i64, cols: i64) -> Layout {
    let (cell_w, cell_h) = (10i64, 20i64);
    let frame = ch.clips.first().map(|c| c.frame_px).unwrap_or(ch.canvas_px);
    let sprite_cols = (frame.0 as i64 + cell_w - 1) / cell_w;
    let sprite_rows = (frame.1 as i64 + cell_h - 1) / cell_h;
    let right = ch
        .clips
        .iter()
        .find(|c| c.name.ends_with("_r"))
        .or(ch.clips.first());
    let left = ch.clips.iter().find(|c| c.name.ends_with("_l")).or(right);
    // Corridor travel composes with a bottom-LEFT anchor: the corridor
    // spans the viewport and the wave walks the sprite across it. (A
    // bottom-right anchor + travel pins the sprite against the
    // viewport clamp at the right edge — caught at the first live gate.)
    let mut travel = ch.travel.clone();
    travel.corridor_cols = cols - 1;
    Layout {
        viewport: CellRect {
            row: 0,
            col: 0,
            rows,
            cols,
        },
        origin_px: (0, 0),
        layers: vec![Layer {
            name: "sprites".into(),
            z_base: 5,
            sprites: vec![SpriteInstance {
                id: "main".into(),
                anchor: AnchorSpec {
                    viewport_point: sprite_overlay::layout::AnchorPoint::BottomLeft,
                    sprite_point: sprite_overlay::layout::AnchorPoint::BottomLeft,
                    offset_row: -2,
                    offset_col: 1,
                },
                size_cells: (sprite_rows, sprite_cols),
                z: 0,
                path: LayoutPath::Corridor(travel),
                clip_right: right.map(|c| c.name.clone()).unwrap_or_default(),
                clip_left: left.map(|c| c.name.clone()).unwrap_or_default(),
            }],
        }],
    }
}

fn cmd_plan(args: &[String]) -> Result<(), String> {
    let spec = arg(args, "--spec").ok_or("plan needs --spec")?;
    let frontend = frontend_arg(args)?;
    let ticks: u64 = arg(args, "--ticks")
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let (ch, dir) = load_character(&spec)?;
    let assets = load_assets(&ch, &dir, true)?;
    let mut engine = Engine::new(
        EngineConfig {
            frontend,
            cell_px: (10, 20),
        },
        ch.clone(),
        demo_layout(&ch, 40, 120),
        assets,
    )?;
    let mut stream = sprite_overlay::ops::OpStream::default();
    for t in 0..ticks {
        stream.extend(engine.tick(t)?);
    }
    stream.extend(engine.stop());
    print!("{}", stream.text());
    eprintln!(
        "stream sha256={} ops={} image_bytes={}",
        stream.hash(),
        stream.ops.len(),
        stream.image_bytes()
    );
    Ok(())
}

fn cmd_check(args: &[String]) -> Result<(), String> {
    let spec = arg(args, "--spec").ok_or("check needs --spec")?;
    let text = std::fs::read_to_string(&spec).map_err(|e| format!("read {spec}: {e}"))?;
    let hash = verify_freeze(&text)?;
    let (ch, _) = load_character(&spec)?;
    match ch.validate() {
        Ok(notes) => {
            println!("OK freeze={hash}");
            for n in notes {
                println!("note: {n}");
            }
            Ok(())
        }
        Err(errors) => Err(format!("invalid: {}", errors.join("; "))),
    }
}

fn cmd_export(args: &[String]) -> Result<(), String> {
    let spec = arg(args, "--spec").ok_or("export needs --spec")?;
    let (ch, _) = load_character(&spec)?;
    if args.iter().any(|a| a == "--clip-spec") {
        println!("{}", ch.export_clip_spec());
    } else {
        println!("{}", ch.export());
    }
    Ok(())
}

fn probe_from_env() -> Probe {
    use std::io::IsTerminal;
    Probe {
        stdout_is_tty: std::io::stdout().is_terminal(),
        inside_editor_terminal: std::env::var("SPRITE_OVERLAY_NESTED").is_ok(),
        term: std::env::var("TERM").unwrap_or_default(),
        term_program: std::env::var("TERM_PROGRAM").unwrap_or_default(),
        pixel_width: std::env::var("SPRITE_OVERLAY_PIXELS_W")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1),
        pixel_height: std::env::var("SPRITE_OVERLAY_PIXELS_H")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1),
        kitty_graphics: match std::env::var("SPRITE_OVERLAY_KITTY_GRAPHICS")
            .ok()
            .as_deref()
        {
            Some("1") | Some("true") | Some("yes") => Some(true),
            Some("0") | Some("false") | Some("no") => Some(false),
            _ => None,
        },
    }
}

fn cmd_detect() -> Result<(), String> {
    match detect(&probe_from_env()) {
        Decision::Proceed(f) => println!("proceed {}", f.name()),
        Decision::Abstain(r) => println!("abstain {r}"),
    }
    Ok(())
}

fn cmd_play(args: &[String]) -> Result<(), String> {
    let spec = arg(args, "--spec").ok_or("play needs --spec")?;
    let tty_path = arg(args, "--tty")
        .ok_or("play needs --tty <pty path> (the bridge resolves /proc/self/fd/1)")?;
    let seconds: u64 = arg(args, "--seconds")
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let log_path = arg(args, "--log");
    let anchor_file = arg(args, "--anchor-file");
    let (ch, dir) = load_character(&spec)?;

    // Detection: the bridge passes the host terminal's identity through
    // the environment; the tty path stands in for the stdout probe.
    let mut probe = probe_from_env();
    probe.stdout_is_tty = tty_path.starts_with("/dev/");
    if let Some(pw) = arg(args, "--pixels") {
        let mut it = pw.split('x');
        probe.pixel_width = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        probe.pixel_height = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    }
    let frontend = match detect(&probe) {
        Decision::Proceed(f) => f,
        Decision::Abstain(reason) => {
            // Clean abstention: no bytes to the tty, exit 0, one line out.
            println!("ABSTAIN {reason}");
            if let Some(lp) = &log_path {
                let _ = std::fs::write(lp, format!("ABSTAIN {reason}\n"));
            }
            return Ok(());
        }
    };
    if strategy_for(frontend) == Strategy::SixelFrames {
        return Err("sixel play is served by the estate sixel encoder lane (G-1); the crate emits sixel ops for it, wire emission is that lane's".into());
    }
    let synthetic = strategy_for(frontend) == Strategy::Filmstrip;
    let assets = load_assets(&ch, &dir, synthetic)?;
    // image-id -> bytes resolver for the backend (ids allocated from 77
    // in clip order by the engine: filmstrip = one id per clip in
    // runtime insertion order; we mirror by re-deriving from assets).
    let mut engine = Engine::new(
        EngineConfig {
            frontend,
            cell_px: (10, 20),
        },
        ch.clone(),
        demo_layout(&ch, 40, 120),
        assets.clone(),
    )?;
    let mut tty = std::fs::OpenOptions::new()
        .write(true)
        .open(&tty_path)
        .map_err(|e| format!("open tty {tty_path}: {e}"))?;
    // The bridge stops the runtime with jobstop (SIGTERM): answer it by
    // breaking the loop so teardown (DeleteAll) always runs — a killed
    // runtime would leave the sprite on screen.
    let term_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, term_flag.clone())
            .map_err(|e| format!("signal register: {e}"))?;
    }
    let mut log = String::new();
    let t0 = Instant::now();
    let mut last_place_ms: Option<u128> = None;
    let mut intervals: Vec<u128> = Vec::new();
    // The play loop runs on the evaluator's stepping clock: 60 Hz,
    // one engine tick per step (cure #3, D-10). The clip frame and
    // the travel position both derive from the tick count inside
    // the engine; travel.tick_ms survives only as the travel's own
    // cadence parameter.
    let total_ticks = seconds * sprite_overlay::program::STEP_HZ;
    for tick in 0..total_ticks {
        if term_flag.load(std::sync::atomic::Ordering::Relaxed) {
            log.push_str("SIGNAL stop requested; tearing down\n");
            break;
        }
        // anchor file: "row col" overrides the layout viewport origin.
        // The values are cells and may be fractional — the bridge
        // forwards the float's configured position verbatim. Convert
        // through pixels with the runtime's cell size (the same
        // (10, 20) the EngineConfig below carries): whole cells go to
        // the viewport origin, the sub-cell remainder rides as the
        // layout's pixel origin. Rounding the fraction away here was
        // the anchor path's half of the stutter-stepping defect
        // (2026-12-19): the host could glide and the sprite would
        // still teleport cell to cell.
        if let Some(af) = &anchor_file
            && let Ok(text) = std::fs::read_to_string(af)
        {
            let nums: Vec<f64> = text
                .split_whitespace()
                .filter_map(|w| w.parse().ok())
                .collect();
            if nums.len() == 2 {
                let mut layout = demo_layout(&ch, 40, 120);
                let (cell_w, cell_h) = (10i64, 20i64);
                let row_px = (nums[0] * cell_h as f64).round() as i64;
                let col_px = (nums[1] * cell_w as f64).round() as i64;
                layout.viewport.row = row_px.div_euclid(cell_h);
                layout.viewport.col = col_px.div_euclid(cell_w);
                layout.origin_px = (col_px.rem_euclid(cell_w), row_px.rem_euclid(cell_h));
                // anchor-file mode: host rect is a point; use Fixed at host
                layout.layers[0].sprites[0].anchor = AnchorSpec {
                    viewport_point: sprite_overlay::layout::AnchorPoint::TopLeft,
                    sprite_point: sprite_overlay::layout::AnchorPoint::TopLeft,
                    offset_row: 0,
                    offset_col: 0,
                };
                // The host rect (editor float) IS the movement: the
                // sprite is fixed to it, no corridor travel on top.
                layout.layers[0].sprites[0].path = LayoutPath::Fixed;
                layout.viewport.rows = 200;
                layout.viewport.cols = 400;
                engine.set_layout(layout);
            }
        }
        let stream = engine.tick(tick)?;
        for op in &stream.ops {
            if let sprite_overlay::ops::Op::Place { .. } = op {
                let now = t0.elapsed().as_millis();
                if let Some(prev) = last_place_ms {
                    intervals.push(now - prev);
                }
                last_place_ms = Some(now);
                log.push_str(&format!("{now} {}\n", op.line()));
            }
            let bytes = render_op(frontend, op, &|id| engine.payload(id));
            tty.write_all(&bytes)
                .map_err(|e| format!("tty write: {e}"))?;
        }
        tty.flush().ok();
        std::thread::sleep(Duration::from_micros(
            1_000_000 / sprite_overlay::program::STEP_HZ,
        ));
    }
    let stop = engine.stop();
    for op in &stop.ops {
        let bytes = render_op(frontend, op, &|id| engine.payload(id));
        tty.write_all(&bytes).ok();
    }
    tty.flush().ok();
    intervals.sort_unstable();
    let median = intervals.get(intervals.len() / 2).copied().unwrap_or(0);
    let p95 = intervals
        .get((intervals.len() * 95) / 100)
        .copied()
        .unwrap_or(0);
    log.push_str(&format!(
        "STATS places={} interval_ms median={} p95={} max={}\n",
        intervals.len() + 1,
        median,
        p95,
        intervals.last().copied().unwrap_or(0)
    ));
    if let Some(lp) = &log_path {
        std::fs::write(lp, &log).map_err(|e| format!("write log: {e}"))?;
    }
    print!("{log}");
    Ok(())
}

/// The phases a bake samples (EVALUATOR-SPEC §4.1: bake/export
/// sample whole *presented* frames only). A clip with an explicit
/// `fps` presents at 30 Hz under the 60 Hz stepping clock: presented
/// frame k sits at stepping tick 2k, phase k·fps/30 — for a 30 fps
/// clip exactly the whole frames (the historical bake), for a
/// 60 fps clip the half frames between them. When the presented
/// count is not a whole number of frames the clip falls back to
/// whole-frame sampling. Clips without `fps` bake whole frames.
fn presented_phases(clip: &sprite_overlay::model::Clip) -> Vec<f64> {
    if let Some(fps) = clip.fps
        && fps > 0
    {
        let total = clip.frames as u64 * sprite_overlay::program::PRESENT_HZ;
        if total.is_multiple_of(fps as u64) {
            let count = total / fps as u64;
            return (0..count)
                .map(|k| k as f64 * fps as f64 / sprite_overlay::program::PRESENT_HZ as f64)
                .collect();
        }
    }
    (0..clip.frames).map(|f| f as f64).collect()
}

fn cmd_bake(args: &[String]) -> Result<(), String> {
    let spec = arg(args, "--spec").ok_or("bake needs --spec")?;
    let (ch, dir) = load_character(&spec)?;
    let out_dir = arg(args, "--out")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.clone());
    let sheet_path = dir.join(&ch.sheet_file);
    let sheet_bytes =
        std::fs::read(&sheet_path).map_err(|e| format!("read {}: {e}", sheet_path.display()))?;
    let sheet = sprite_overlay::render::decode_png(&sheet_bytes)?;
    let flip_from = arg(args, "--flip-from");
    let only = arg(args, "--clip");
    for clip in &ch.clips {
        if let Some(name) = &only
            && &clip.name != name
        {
            continue;
        }
        // The clip actually evaluated: with --flip-from, the named
        // source clip's rig, mirrored per frame into this clip's
        // files (a profile character's opposite-direction clip) —
        // the direction mirror, a frozen-form equivalent; it is not
        // the flipY post-pass (that is the clip flag `flip_y`,
        // applied inside evaluation, EVALUATOR-SPEC D-08).
        let (eval_clip, flip) = match &flip_from {
            Some(src) => {
                let s = ch
                    .clips
                    .iter()
                    .find(|c| &c.name == src)
                    .ok_or_else(|| format!("--flip-from names unknown clip '{src}'"))?;
                (s, true)
            }
            None => (clip, false),
        };
        let has_rig = eval_clip.layers.iter().any(|l| l.interp == "hermite");
        if !has_rig {
            println!(
                "BAKE clip={} skipped (no hermite layers; assets are authored files)",
                clip.name
            );
            continue;
        }
        let mut frames: Vec<Vec<u8>> = Vec::new();
        let mut frame_hashes = String::new();
        for (f, phase) in presented_phases(eval_clip).into_iter().enumerate() {
            let pose = sprite_overlay::rig::evaluate(&ch, eval_clip, phase);
            let mut img = sprite_overlay::render::render_frame(&ch, &sheet, &pose, None);
            if flip {
                img = sprite_overlay::render::flip_horizontal(&img);
            }
            let png = sprite_overlay::render::encode_png(&img)?;
            let path = out_dir.join(format!("{}_f{f}.png", clip.name));
            std::fs::write(&path, &png).map_err(|e| format!("write {}: {e}", path.display()))?;
            frame_hashes.push_str(&sprite_overlay::sha::sha256_hex(&png));
            frames.push(png);
        }
        // Filmstrip: the evaluated frames side by side.
        let (fw, fh) = (ch.canvas_px.0, ch.canvas_px.1);
        let mut strip = sprite_overlay::render::RgbaImage::new(fw * frames.len() as u32, fh);
        for (i, png) in frames.iter().enumerate() {
            let img = sprite_overlay::render::decode_png(png)?;
            for y in 0..fh {
                for x in 0..fw {
                    let si = ((y * fw + x) * 4) as usize;
                    let di = ((y * strip.w + i as u32 * fw + x) * 4) as usize;
                    strip.px[di..di + 4].copy_from_slice(&img.px[si..si + 4]);
                }
            }
        }
        let strip_png = sprite_overlay::render::encode_png(&strip)?;
        let strip_path = out_dir.join(&clip.strip_file);
        std::fs::write(&strip_path, &strip_png)
            .map_err(|e| format!("write {}: {e}", strip_path.display()))?;
        println!(
            "BAKE clip={} frames={} strip={} strip_sha256={} frames_sha256={}",
            clip.name,
            frames.len(),
            clip.strip_file,
            sprite_overlay::sha::sha256_hex(&strip_png),
            sprite_overlay::sha::sha256_hex(frame_hashes.as_bytes()),
        );
    }
    Ok(())
}

fn cmd_traj(args: &[String]) -> Result<(), String> {
    let spec = arg(args, "--spec").ok_or("traj needs --spec")?;
    let clip_name = arg(args, "--clip").ok_or("traj needs --clip")?;
    let stepped = args.iter().any(|a| a == "--stepped");
    let samples: u64 = arg(args, "--samples-per-frame")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
        .max(1);
    let (ch, _) = load_character(&spec)?;
    let clip = ch
        .clips
        .iter()
        .find(|c| c.name == clip_name)
        .ok_or_else(|| format!("unknown clip '{clip_name}'"))?;
    println!("frame,part,pivot_x,pivot_y,tip_x,tip_y,rot_deg");
    for f in 0..clip.frames {
        for j in 0..samples {
            let phase = f as f64 + j as f64 / samples as f64;
            let label = if samples == 1 {
                format!("{f}")
            } else {
                format!("{phase:.2}")
            };
            let pose = if stepped {
                sprite_overlay::rig::evaluate_stepped(&ch, clip, phase)
            } else {
                sprite_overlay::rig::evaluate(&ch, clip, phase)
            };
            let worlds = sprite_overlay::rig::solve(&ch, &pose);
            for part in &ch.parts {
                let w = worlds[&part.name];
                // The distal probe: the cell-bottom point on the pivot
                // column — for a downward-drawn limb, its far end (the
                // ankle/wrist end of the segment).
                let tip = sprite_overlay::rig::world_point(
                    &w,
                    part,
                    (part.pivot.0 as f64, ch.cell_px.1 as f64),
                );
                // Rotation is reported wrapped to (−180, 180]
                // (EVALUATOR-SPEC D-15).
                let mut deg = sprite_overlay::rig::wrap_pi(w.rot) * 180.0 / std::f64::consts::PI;
                if deg <= -180.0 {
                    deg += 360.0;
                }
                println!(
                    "{label},{},{:.3},{:.3},{:.3},{:.3},{:.3}",
                    part.name, w.pos.0, w.pos.1, tip.0, tip.1, deg
                );
            }
        }
    }
    Ok(())
}

fn cmd_tui(args: &[String]) -> Result<(), String> {
    let character = match arg(args, "--character") {
        Some(path) => load_character(&path)?.0,
        None => Character::new("new-character"),
    };
    let creator = Creator::new(character);
    sprite_overlay::tui::run(creator, arg(args, "--export")).map_err(|e| format!("tui: {e}"))
}

fn usage() -> &'static str {
    "usage: sprite-overlay <plan|check|export|detect|play|bake|traj|tui> [options]\n  plan --spec F --frontend kitty|ghostty|foot-sixel --ticks N\n  check --spec F\n  export --spec F [--clip-spec]\n  detect\n  play --spec F --tty PATH [--anchor-file F] [--seconds N] [--log F] [--pixels WxH]\n  bake --spec F [--clip NAME] [--flip-from CLIP] [--out DIR]\n  traj --spec F --clip NAME [--stepped] [--samples-per-frame N]\n  tui [--character F] [--export PATH]"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(|s| s.as_str()) {
        Some("plan") => cmd_plan(&args),
        Some("check") => cmd_check(&args),
        Some("export") => cmd_export(&args),
        Some("detect") => cmd_detect(),
        Some("play") => cmd_play(&args),
        Some("bake") => cmd_bake(&args),
        Some("traj") => cmd_traj(&args),
        Some("tui") => cmd_tui(&args),
        _ => {
            eprintln!("{}", usage());
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sprite-overlay: {e}");
            ExitCode::FAILURE
        }
    }
}
