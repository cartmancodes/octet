//! Hand-packed code that rustfmt can't reflow shows up as very long lines.
mod common;

/// Test infrastructure, not product code.
const NOT_PRODUCT: [&str; 2] = ["octet-gate", "octet-testkit"];

#[test]
fn product_code_has_no_line_over_120_characters_outside_a_lone_literal() {
    let mut long = Vec::new();
    for krate in std::fs::read_dir(common::root().join("crates")).unwrap() {
        let krate = krate.unwrap().path();
        // A stray file such as `.DS_Store` is not a crate.
        if !krate.is_dir() || NOT_PRODUCT.iter().any(|name| krate.ends_with(name)) {
            continue;
        }
        for path in common::files_under(&krate.join("src"), &common::is_rust) {
            let text = std::fs::read_to_string(&path).unwrap();
            for (n, line) in text.lines().enumerate() {
                let trimmed = line.trim_start();
                let lone = trimmed.starts_with('"') || trimmed.starts_with("r#\"");
                if line.chars().count() > 120 && !lone {
                    long.push(format!("{}:{}", path.display(), n + 1));
                }
            }
        }
    }
    assert!(
        long.is_empty(),
        "lines over 120 characters:\n{}",
        long.join("\n")
    );
}

/// The lines (from 1) in `text` where a run of the `octet` binary starts
/// with neither `--journal-dir` nor a `HOME` of its own, and how many runs
/// there are. A run is read from its `Command::new` to where it starts
/// (`.spawn()`, `.output()`, `.status()`, or a helper's `::spawn(command)`).
fn unguarded_runs(text: &str) -> (Vec<usize>, usize) {
    let binary = concat!("CARGO_BIN_EXE_", "octet\")");
    let starts = |line: &str| {
        [".spawn()", ".output()", ".status()", "::spawn(command)"]
            .iter()
            .any(|start| line.contains(start))
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut unguarded = Vec::new();
    let mut runs = 0;
    for (n, line) in lines.iter().enumerate() {
        if !line.contains(binary) || line.contains("concat!") {
            continue;
        }
        runs += 1;
        let end = (n..lines.len())
            .find(|&at| starts(lines[at]))
            .unwrap_or(lines.len() - 1);
        let run = lines[n..=end].join("\n");
        if !(run.contains("\"--journal-dir\"") || run.contains(".env(\"HOME\"")) {
            unguarded.push(n + 1);
        }
    }
    (unguarded, runs)
}

/// Every test run of the `octet` binary keeps off the developer's own data
/// folder, where `settings.json` names the default Claude sign-in and the
/// key's store (the real keychain): each one passes `--journal-dir` (a test's
/// own folder), or sets `HOME` (a throwaway one) for a run that takes none.
/// A test that runs `--engine claude`, or anything that reads the default
/// sign-in, can then never read the real settings or keychain.
#[test]
fn every_run_of_the_binary_in_a_test_has_its_own_data_folder() {
    let mut unguarded = Vec::new();
    let mut runs = 0;
    for path in common::files_under(&common::root().join("crates"), &common::is_rust) {
        let (lines, found) = unguarded_runs(&std::fs::read_to_string(&path).unwrap());
        runs += found;
        unguarded.extend(lines.iter().map(|n| format!("{}:{n}", path.display())));
    }
    assert!(runs > 10, "the scan found the runs ({runs})");
    assert!(
        unguarded.is_empty(),
        "runs of octet that could read the real data folder (pass --journal-dir):\n{}",
        unguarded.join("\n")
    );
}

#[test]
fn the_data_folder_guard_catches_a_run_without_one() {
    let call = concat!("Command::new(env!(\"CARGO_BIN_EXE_", "octet\"))");
    let bad = format!(
        "let out = {call}\n    .args([\"--engine\", \"claude\", \"-p\", \"hi\"])\n    .output()\n    .unwrap();\n"
    );
    assert_eq!(unguarded_runs(&bad), (vec![1], 1));
    let good = format!(
        "let mut c = {call};\nc.arg(\"--journal-dir\").arg(dir);\nlet child = c.spawn();\n"
    );
    assert_eq!(unguarded_runs(&good), (vec![], 1));
    // A later run's folder does not cover an earlier one.
    assert_eq!(unguarded_runs(&format!("{bad}{good}")), (vec![1], 2));
}
