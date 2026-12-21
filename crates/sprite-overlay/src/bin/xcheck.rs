//! Cross-implementation check dump (cure #3): prints this crate's
//! sampler outputs on the shared input grids that the fleet's
//! sprite-motion-core reference bin prints on primo (mirror
//! `~/.GH/Qompass/sprite-motion`, branch `pax/leg4-build`). The
//! two dumps must agree line for line within the quantisation
//! tolerances the integration test states; any disagreement is a
//! finding against one of the implementations. The committed
//! reference is `tests/xcheck_reference.txt` (provenance in its
//! header); `tests/cross_check.rs` asserts against it.

use sprite_overlay::model::{Character, Clip, ClipLayer, Guide, Part, PartKey};
use sprite_overlay::rig::{evaluate, evaluate_ease, sample_open, sample_track};
use std::collections::BTreeMap;

fn key(dx: i64, rot: i64, scale: i64) -> PartKey {
    PartKey::Transform([dx, 0, rot, scale])
}

fn maji_clip(wrap: &str) -> (Character, Clip) {
    let mut ch = Character::new("xcheck");
    ch.cell_px = (100, 100);
    ch.parts.push(Part {
        name: "p".into(),
        cell: (0, 0),
        at: (0, 0),
        pivot: (50, 50),
        z: 0,
        color: 0,
        visible: true,
        parent: None,
    });
    let mut layer = ClipLayer::maji_ease(
        "absolute",
        vec![
            (0, BTreeMap::from([("p".to_string(), key(0, 0, 1000))])),
            (
                250,
                BTreeMap::from([("p".to_string(), key(3000, 500, 1100))]),
            ),
            (
                600,
                BTreeMap::from([("p".to_string(), key(-2000, -300, 900))]),
            ),
        ],
    );
    layer.wrap_mode = wrap.to_string();
    layer.eases = vec![
        (0, BTreeMap::from([("p".to_string(), [1000, 0])])),
        (250, BTreeMap::from([("p".to_string(), [0, 0])])),
        (600, BTreeMap::from([("p".to_string(), [0, 1500])])),
    ];
    let clip = Clip::new("c", 33, 1000, "c.png", (100, 100), vec![layer]);
    (ch, clip)
}

fn main() {
    // Grid A — the ease family.
    for (ease, back) in [
        (0.0, 0.0),
        (0.5, 0.0),
        (1.0, 0.0),
        (0.25, 0.0),
        (0.0, 1.0),
        (0.0, 2.0),
        (0.7, 1.5),
    ] {
        for u in [0.0, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
            println!(
                "ease {u:.2} {ease:.2} {back:.2} {:.10}",
                evaluate_ease(u, ease, back)
            );
        }
    }
    // Grid B — periodic Hermite over uniform keys (the fleet's
    // `cycle` construction).
    let keys = [0.0, 2.0, 3.0, 3.0, -1.0];
    let pts: Vec<(f64, f64)> = keys
        .iter()
        .enumerate()
        .map(|(i, v)| (i as f64, *v))
        .collect();
    for i in 0..=20 {
        let f = i as f64 / 20.0;
        println!(
            "cycle {f:.2} {:.10}",
            sample_track(&pts, 5.0, f * 5.0, false)
        );
    }
    // Grid C — the open curveValue form.
    let open_pts = [(0.0, 0.0), (2.0, 10.0), (3.0, 10.0), (7.0, -4.0)];
    for t in [-1.0, 0.0, 0.5, 1.0, 2.5, 4.0, 6.9, 7.0, 9.0] {
        println!("open {t:.2} {:.10}", sample_open(&open_pts, t, false));
    }
    // Grid D — a full maji_ease track through compile-equivalent
    // dense phases: loop (fleet FemaleLoop, step 2 over 1000) and
    // one-shot (fleet OneShot over 500, every 25th frame).
    let (ch, clip) = maji_clip("loop");
    for frame in 0..500u64 {
        let t = evaluate(&ch, &clip, frame as f64 * 2.0)["p"].transform;
        println!("clip {frame} {:.6} {:.6} {:.6}", t.dx, t.rot, t.scale);
    }
    let (ch, clip) = maji_clip("one-shot");
    for frame in (0..500u64).step_by(25) {
        let phase = frame as f64 / 500.0;
        let t = evaluate(&ch, &clip, phase * 1000.0)["p"].transform;
        println!("clip1 {frame} {:.6} {:.6} {:.6}", t.dx, t.rot, t.scale);
    }
    // Grid E — the additive-scale convention: base 1.0 + additive
    // deviation 0.25, in fleet milli-percent (100000 = 1.0).
    let base = sprite_overlay::rig::Transform {
        dx: 0.0,
        dy: 0.0,
        rot: 0.0,
        scale: 1.0,
    };
    let add = sprite_overlay::rig::Transform {
        dx: 0.0,
        dy: 0.0,
        rot: 0.0,
        scale: 0.25,
    };
    println!("compose {}", (base.add(add).scale * 100_000.0) as i64);
    // Grid F — the guide stage on channel 0 (dx).
    for (current, allowance) in [(5.0, 0), (5.0, 2000), (12.0, 2000)] {
        let layer = ClipLayer::hermite(
            "absolute",
            vec![(
                0,
                BTreeMap::from([(
                    "p".to_string(),
                    PartKey::Transform([(current * 1000.0) as i64, 0, 0, 1000]),
                )]),
            )],
        );
        let (mut ch2, _) = maji_clip("loop");
        ch2.clips.clear();
        let mut clip2 = Clip::new("g", 33, 8, "g.png", (100, 100), vec![layer]);
        clip2.guides = vec![Guide {
            part: "p".to_string(),
            channel: 0,
            allowance_milli: allowance,
            keys: vec![(0, 0), (2000, 10_000), (3000, 10_000), (7000, -4000)],
        }];
        ch2.clips.push(clip2);
        let clip2 = &ch2.clips[0];
        for t in [0.5, 1.0, 2.5, 4.0, 6.9] {
            let dx = evaluate(&ch2, clip2, t)["p"].transform.dx;
            println!("guide {t:.2} {current:.2} {allowance} {dx:.10}");
        }
    }
}
