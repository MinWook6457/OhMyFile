//! Time file-name searches against a saved index, one keystroke at a time.
//! usage: search_bench <files.idx> <root>...    (roots must match the ones the index was built for)
use ohmyfile_core::files::{FileCfg, FileService};
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let cache = args.next().expect("files.idx path");
    let roots: Vec<String> = args.collect();
    let svc = FileService::new(cache.into(), FileCfg { roots, exclude: vec![] });
    assert!(svc.load_cache(), "index not loaded (do the roots match?)");
    svc.search("warm up", "name", false);

    // What the search box sends while typing, including Korean IME composition steps.
    let typed: &[(&str, &[&str])] = &[
        ("보고서", &["ㅂ", "보", "복", "보고", "보곳", "보고서"]),
        ("report", &["r", "re", "rep", "repo", "repor", "report"]),
        ("report 2026", &["report", "report 2", "report 20", "report 202", "report 2026"]),
        ("backspace", &["report", "repor", "repo", "rep"]),
        ("ext:pdf 계획", &["ext:pdf", "ext:pdf 계", "ext:pdf 계획"]),
        ("wildcard", &["*.hwp"]),
        ("path", &["windows\\sys", "windows\\syst", "windows\\system32"]),
    ];
    for sort in ["name", "modified"] {
        println!("== sort by {sort} (median of 9, ms)");
        for (label, steps) in typed {
            let mut times = vec![Vec::new(); steps.len()];
            let mut totals = vec![0; steps.len()];
            for round in 0..9 {
                // Unrelated searches in between, so a round does not start from its own results.
                for k in 0..8 {
                    svc.search(&format!("zz{round}{k}"), "name", false);
                }
                for (k, s) in steps.iter().enumerate() {
                    let t = Instant::now();
                    totals[k] = svc.search(s, sort, true).total;
                    times[k].push(t.elapsed().as_secs_f64() * 1000.0);
                }
            }
            let cells: Vec<String> = steps
                .iter()
                .enumerate()
                .map(|(k, s)| {
                    times[k].sort_by(f64::total_cmp);
                    format!("{s} {:.1} [{}]", times[k][4], totals[k])
                })
                .collect();
            println!("{label}: {}", cells.join(" | "));
        }
    }
}
