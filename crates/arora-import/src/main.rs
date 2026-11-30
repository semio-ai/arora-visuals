use std::path::{Path, PathBuf};
use std::process::ExitCode;

use arora_import::morph_triangles::{Outcome as PartOutcome, Part, ShapeKind, STILL_FOLDS};
use arora_import::{diagnose, optimize_morph_triangles, repair, Diagnosis, Mode, RepairOptions};

const USAGE: &str = "\
Run optional import passes over .glb files. A mesh pass rewrites mesh
data only and preserves the JSON chunk byte-for-byte; a repair rewrites
only the JSON fields of the defects it is asked to fix.

Usage: arora-import <PASS>... [OPTIONS] <input.glb>...
       arora-import --diagnose <input.glb>...

Passes (at least one; repairs run before the mesh passes):
      --repair-node-transforms
                         Rebuild node rotations, translations and scales
                         written with null components: a rotation or
                         translation from the origin of the joint the node
                         carries, a missing component taken as 0, and a
                         field with no joint to go by dropped.
      --repair-zero-vertex-colours
                         Drop COLOR_0 attributes that are zero on every
                         vertex, which a renderer following glTF draws black.
      --morph-triangles[=safe|overall]
                         Re-triangulate each part modelled as one large
                         polygon so its triangles stay unfolded across its
                         morph targets, and report the shapes that still
                         fold. Only index data changes.
                         safe (the default): a part is rewritten only when
                           no checked shape (each target, each pair of
                           targets, at full and half weight) comes out
                           visibly worse.
                         overall: a part is rewritten whenever the checked
                           shapes improve overall; blends that got worse
                           are listed.

Options:
      --diagnose       List every defect a repair fixes, write nothing, and
                       exit with status 1 when any input has one. Takes no
                       pass.
  -o, --output <path>  Write the result to <path> instead of rewriting the
                       input (single input only).
      --dry-run        Report what would change without writing anything.
      --check          Like --dry-run, but exit with status 1 when any
                       input would change (for CI).
  -h, --help           Print this help.

Without --output, inputs are rewritten in place; the original bytes are
first saved next to the input as <input>.bak (an existing backup is
overwritten). Files the passes would not change are left untouched.

Exit status: 0 success, 1 --check found files that would change, 2 error.
";

/// A shape is listed when its reversed area, before or after, exceeds this
/// fraction of its area; below it the difference is not visible.
const LISTED: f64 = 0.001;

struct Options {
    inputs: Vec<PathBuf>,
    output: Option<PathBuf>,
    dry_run: bool,
    check: bool,
    diagnose: bool,
    repair: RepairOptions,
    /// The morph-triangle pass's mode, when that pass is chosen.
    morph_triangles: Option<Mode>,
}

/// `Ok(None)` means help was printed and the process should exit cleanly.
fn parse_args(args: &[String]) -> Result<Option<Options>, String> {
    let mut inputs = Vec::new();
    let mut output = None;
    let mut dry_run = false;
    let mut check = false;
    let mut morph_triangles = None;
    let mut repair = RepairOptions::default();
    let mut diagnose = false;
    let mut positional_only = false;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if positional_only || !arg.starts_with('-') {
            inputs.push(PathBuf::from(arg));
            continue;
        }
        match arg.as_str() {
            "--" => positional_only = true,
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "-o" | "--output" => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("{arg} requires a path"))?;
                output = Some(PathBuf::from(value));
            }
            "--dry-run" => dry_run = true,
            "--check" => check = true,
            "--repair-node-transforms" => repair.node_transforms = true,
            "--repair-zero-vertex-colours" => repair.zero_vertex_colours = true,
            "--diagnose" => diagnose = true,
            "--morph-triangles" | "--morph-triangles=safe" => morph_triangles = Some(Mode::Safe),
            "--morph-triangles=overall" => morph_triangles = Some(Mode::Overall),
            other => {
                if let Some(value) = other.strip_prefix("--output=") {
                    output = Some(PathBuf::from(value));
                } else {
                    return Err(format!("unknown option '{other}'"));
                }
            }
        }
    }
    let any_pass = morph_triangles.is_some() || repair != RepairOptions::default();
    if diagnose && any_pass {
        return Err("--diagnose takes no pass".to_string());
    }
    if !diagnose && !any_pass {
        return Err("no pass selected (use --repair-node-transforms, \
             --repair-zero-vertex-colours or --morph-triangles; or --diagnose)"
            .to_string());
    }
    if inputs.is_empty() {
        return Err("no input files given".to_string());
    }
    if output.is_some() && inputs.len() > 1 {
        return Err("--output requires exactly one input".to_string());
    }
    Ok(Some(Options {
        inputs,
        output,
        dry_run,
        check,
        diagnose,
        repair,
        morph_triangles,
    }))
}

enum Outcome {
    Unchanged,
    WouldChange,
    Rewritten,
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

fn percent(fraction: Option<f64>) -> String {
    match fraction {
        Some(f) => format!("{:.1}%", f * 100.0),
        None => "no area".to_string(),
    }
}

fn print_part(path: &Path, part: &Part) {
    let still_folds = part.folds.iter().any(|f| {
        !matches!(f.kind, ShapeKind::Blend | ShapeKind::BlendHalfway)
            && f.after.unwrap_or(0.0) > STILL_FOLDS
    });
    // A part left as it was is only worth a line when it still folds, or
    // when safe mode declined a rewrite overall mode would make.
    if part.outcome == PartOutcome::Kept && !still_folds {
        return;
    }
    let name = part
        .mesh_name
        .clone()
        .unwrap_or_else(|| format!("mesh {}", part.mesh));
    let what = match &part.outcome {
        PartOutcome::Retriangulated if !part.flat => {
            "retriangulated (not flat, so its surface changed too)".to_string()
        }
        PartOutcome::Retriangulated => "retriangulated".to_string(),
        PartOutcome::Kept => "kept".to_string(),
        PartOutcome::Declined if !part.flat => {
            "kept (not flat: other triangles would change its surface; overall mode rewrites it)"
                .to_string()
        }
        PartOutcome::Declined => {
            "kept (overall mode would rewrite it, making some checked shape worse)".to_string()
        }
        PartOutcome::Skipped(why) => format!("skipped: {why}"),
    };
    println!(
        "{}: {name} (primitive {}, {} vertices): {what}",
        path.display(),
        part.primitive,
        part.vertices
    );
    for fold in &part.folds {
        let worst = fold.before.unwrap_or(0.0).max(fold.after.unwrap_or(0.0));
        if worst <= LISTED {
            continue;
        }
        // Blends of two targets number in the hundreds; one is listed only
        // when the rewrite made it worse.
        let blend = matches!(fold.kind, ShapeKind::Blend | ShapeKind::BlendHalfway);
        if blend && !fold.visibly_worse {
            continue;
        }
        let flag = if blend {
            "  worse"
        } else if fold.after.unwrap_or(0.0) > STILL_FOLDS {
            "  still folds"
        } else {
            ""
        };
        println!(
            "    {:<24} folded {} -> {}{flag}",
            fold.shape,
            percent(fold.before),
            percent(fold.after)
        );
    }
    // Blends are listed above only when they got worse; say how many there
    // are each way, so a rewrite whose listed lines all got worse is not
    // mistaken for a rewrite that made nothing better.
    let blends = part
        .folds
        .iter()
        .filter(|f| matches!(f.kind, ShapeKind::Blend | ShapeKind::BlendHalfway));
    let (better, worse) = blends.fold((0, 0), |(better, worse), f| {
        (
            better + usize::from(f.visibly_better),
            worse + usize::from(f.visibly_worse),
        )
    });
    if better + worse > 0 {
        println!("    blends of two targets: {better} better, {worse} worse");
    }
}

/// Prints each defect found, and for a repair run whether it was fixed or
/// which flag would fix it.
fn print_diagnosis(path: &Path, diagnosis: &Diagnosis, applied: Option<RepairOptions>) {
    let state = |fixed: bool, flag: &str| match applied {
        Some(_) if fixed => "rebuilt".to_string(),
        _ => format!("needs {flag}"),
    };
    let fix_nodes = applied.is_some_and(|o| o.node_transforms);
    for node in &diagnosis.node_transforms {
        let fields: Vec<&str> = [
            (node.rotation, "rotation"),
            (node.translation, "translation"),
            (node.scale, "scale"),
        ]
        .into_iter()
        .filter_map(|(broken, name)| broken.then_some(name))
        .collect();
        println!(
            "{}: node {}: {} not valid glTF: {}",
            path.display(),
            node.node,
            fields.join(", "),
            state(fix_nodes, "--repair-node-transforms")
        );
    }
    let fix_colours = applied.is_some_and(|o| o.zero_vertex_colours);
    for found in &diagnosis.zero_vertex_colours {
        let name = found
            .mesh_name
            .clone()
            .unwrap_or_else(|| format!("mesh {}", found.mesh));
        let what = if fix_colours {
            "dropped".to_string()
        } else {
            state(false, "--repair-zero-vertex-colours")
        };
        println!(
            "{}: {name} (primitive {}): COLOR_0 is zero on every vertex: {what}",
            path.display(),
            found.primitive
        );
    }
}

fn process_file(path: &Path, options: &Options) -> Result<Outcome, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read: {e}"))?;
    if options.diagnose {
        let diagnosis = diagnose(&bytes).map_err(|e| e.to_string())?;
        print_diagnosis(path, &diagnosis, None);
        if diagnosis.is_clean() {
            println!("{}: no defects", path.display());
            return Ok(Outcome::Unchanged);
        }
        return Ok(Outcome::WouldChange);
    }
    // Each pass reads what the one before it wrote; `None` until one
    // changes something.
    let mut changed: Option<Vec<u8>> = None;
    if options.repair != RepairOptions::default() {
        let repaired = repair(&bytes, options.repair).map_err(|e| e.to_string())?;
        print_diagnosis(path, &repaired.diagnosis, Some(options.repair));
        changed = repaired.bytes;
    }
    if let Some(mode) = options.morph_triangles {
        let input = changed.as_deref().unwrap_or(&bytes);
        let optimized = optimize_morph_triangles(input, mode).map_err(|e| e.to_string())?;
        for part in &optimized.report.parts {
            print_part(path, part);
        }
        if optimized.bytes.is_some() {
            changed = optimized.bytes;
        }
    }
    let Some(out_bytes) = changed else {
        // --output names where the result goes, so it is written even when
        // the result is the input: a stale file left there would read as
        // this run's output.
        if let (Some(output), false) = (&options.output, options.dry_run || options.check) {
            std::fs::write(output, &bytes)
                .map_err(|e| format!("write {}: {e}", output.display()))?;
            println!("{}: unchanged -> {}", path.display(), output.display());
        } else {
            println!("{}: unchanged", path.display());
        }
        return Ok(Outcome::Unchanged);
    };
    if options.dry_run || options.check {
        println!("{}: would update", path.display());
        return Ok(Outcome::WouldChange);
    }
    match &options.output {
        Some(output) => {
            std::fs::write(output, &out_bytes)
                .map_err(|e| format!("write {}: {e}", output.display()))?;
            println!("{}: updated -> {}", path.display(), output.display());
        }
        None => {
            let backup = backup_path(path);
            std::fs::write(&backup, &bytes)
                .map_err(|e| format!("write backup {}: {e}", backup.display()))?;
            std::fs::write(path, &out_bytes).map_err(|e| format!("write: {e}"))?;
            println!("{}: updated (backup: {})", path.display(), backup.display());
        }
    }
    Ok(Outcome::Rewritten)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = match parse_args(&args) {
        Ok(Some(options)) => options,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            eprintln!("Run with --help for usage.");
            return ExitCode::from(2);
        }
    };
    let mut failed = false;
    let mut would_change = false;
    for input in &options.inputs {
        match process_file(input, &options) {
            Ok(Outcome::WouldChange) => would_change = true,
            Ok(Outcome::Unchanged | Outcome::Rewritten) => {}
            Err(message) => {
                eprintln!("{}: error: {message}", input.display());
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::from(2)
    } else if (options.check || options.diagnose) && would_change {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
