//! Threshold input for the extension-index ticket (NCMD-59): p95 of `/pdf` against a synthetic File
//! index of ~100k files. The bench is `#[ignore]`d; the fixture generator is a normal, pure test.
use naobi_launcher::file_index::FileIndex;
use rusqlite::{params, Connection};
use std::time::Instant;

const EXTS: [&str; 10] = [
    "pdf", "txt", "png", "rs", "docx", "md", "jpg", "zip", "mp3", "toml",
];

/// File `i` of the fixture: `(path, name)`. Deterministic; every 10th file is a pdf; some names
/// contain "report" so `report /pdf` has real work to do.
fn fixture(i: usize) -> (String, String) {
    let ext = EXTS[i % EXTS.len()];
    let stem = if i.is_multiple_of(7) {
        "report"
    } else {
        "file"
    };
    let name = format!("{stem}_{i}.{ext}");
    let path = format!(r"C:\fixture\d{}\f{}\{name}", i / 10_000, i / 100 % 100);
    (path, name)
}

#[test]
fn fixture_is_deterministic_unique_and_one_tenth_pdf() {
    assert_eq!(fixture(0), fixture(0));
    assert_eq!(
        fixture(70),
        (
            r"C:\fixture\d0\f0\report_70.pdf".to_string(),
            "report_70.pdf".to_string()
        )
    );
    let all: Vec<_> = (0..1000).map(fixture).collect();
    let paths: std::collections::HashSet<_> = all.iter().map(|f| &f.0).collect();
    assert_eq!(paths.len(), 1000);
    assert_eq!(all.iter().filter(|f| f.1.ends_with(".pdf")).count(), 100);
}

type R<T> = Result<T, Box<dyn std::error::Error>>;

fn build(dir: &std::path::Path, n: usize) -> R<FileIndex> {
    let db = dir.join("files.db");
    drop(FileIndex::open(&db)?);
    let mut conn = Connection::open(&db)?;
    let tx = conn.transaction()?;
    {
        let mut ins =
            tx.prepare("INSERT INTO files (path, name, ext, gen) VALUES (?1, ?2, ?3, 1)")?;
        for i in 0..n {
            let (p, name) = fixture(i);
            let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
            ins.execute(params![p, name, ext])?;
        }
    }
    tx.commit()?;
    Ok(FileIndex::open_reader(&db)?)
}

/// Nearest-rank p95 in ms of `runs` searches, and the hit count of the last one.
fn p95(index: &FileIndex, query: &str, runs: usize) -> R<(f64, usize)> {
    let mut ms = Vec::with_capacity(runs);
    let mut hits = 0;
    for _ in 0..runs {
        let t = Instant::now();
        hits = index.search(query, 30)?.len();
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    ms.sort_by(f64::total_cmp);
    Ok((ms[(runs * 95).div_ceil(100) - 1], hits))
}

#[test]
fn bench_harness_finds_pdfs_in_a_small_index() -> R<()> {
    let dir = std::env::temp_dir().join(format!("naobi-ffp-small-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let index = build(&dir, 1000)?;
    let (_, hits) = p95(&index, "/pdf", 3)?;
    let (_, report_hits) = p95(&index, "report /pdf", 3)?;
    drop(index);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(hits, 30);
    assert!(report_hits > 0 && report_hits <= 30);
    Ok(())
}

/// cargo test -p naobi-launcher --release --test file_filter_perf -- --ignored --nocapture
#[test]
#[ignore = "perf: run manually"]
fn pdf_filter_p95_over_100k_files() -> R<()> {
    let dir = std::env::temp_dir().join(format!("naobi-ffp-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let index = build(&dir, 100_000)?;
    for q in ["/pdf", "report /pdf"] {
        index.search(q, 30)?; // warm the statement cache and page cache
        let (p, hits) = p95(&index, q, 200)?;
        println!("perf file_filter query={q:?} files=100000 runs=200 hits={hits} p95_ms={p:.2}");
    }
    drop(index);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
