//! Cross-implementation agreement (cure #3): this crate's sampler
//! outputs against the fleet's sprite-motion-core, on shared input
//! grids. The reference dump was produced on primo by a seat bin
//! linked against sprite-motion-core (mirror
//! `~/.GH/Qompass/sprite-motion`, branch `pax/leg4-build` @
//! 4486eab) — see the header of `tests/xcheck_reference.txt`.
//!
//! The pure grids (ease, cycle, open, guide) must agree to float
//! printing precision: the two implementations are the same
//! constructions and in fact agree bit-exactly. The compiled grids
//! (clip, clip1) pass through sprite-motion-core's integer
//! quantisation, so they carry milli tolerances (half a quantum:
//! 0.0005 in position/rotation units, 5e-6 in scale) plus a small
//! float-path allowance. Any failure here is a finding against one
//! of the two implementations — investigate, do not re-baseline
//! casually.

use std::process::Command;

fn dump(bin: &str) -> String {
    let out = Command::new(bin)
        .output()
        .expect("run the xcheck bin (same package)");
    assert!(out.status.success(), "xcheck bin failed: {out:?}");
    String::from_utf8(out.stdout).expect("xcheck output is utf-8")
}

#[test]
fn samplers_agree_with_sprite_motion_core() {
    let reference = include_str!("xcheck_reference.txt");
    let mine = dump(env!("CARGO_BIN_EXE_xcheck"));
    let ref_lines: Vec<&str> = reference
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .collect();
    let my_lines: Vec<&str> = mine.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(
        ref_lines.len(),
        my_lines.len(),
        "grid sizes differ ({} reference vs {} crate)",
        ref_lines.len(),
        my_lines.len()
    );
    for (i, (r, m)) in ref_lines.iter().zip(&my_lines).enumerate() {
        let rp: Vec<&str> = r.split_whitespace().collect();
        let mp: Vec<&str> = m.split_whitespace().collect();
        assert_eq!(rp.len(), mp.len(), "line {i}: shape differs: {r} vs {m}");
        let kind = rp[0];
        // Key columns must match exactly; value columns within the
        // grid's tolerance.
        let (key_cols, tols): (usize, &[f64]) = match kind {
            "clip" | "clip1" => (2, &[0.0011, 0.0011, 0.000_011]),
            "compose" => (1, &[0.0]),
            _ => (rp.len() - 1, &[1e-8]),
        };
        for (j, (a, b)) in rp.iter().zip(&mp).enumerate() {
            if j < key_cols {
                assert_eq!(a, b, "line {i} col {j}: key mismatch: {r} vs {m}");
            } else {
                let (a, b) = (a.parse::<f64>().unwrap(), b.parse::<f64>().unwrap());
                let tol = tols[(j - key_cols).min(tols.len() - 1)];
                assert!(
                    (a - b).abs() <= tol,
                    "line {i} ({kind}) col {j}: reference {a} vs crate {b} (tol {tol})"
                );
            }
        }
    }
}
