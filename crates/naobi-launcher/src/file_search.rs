//! File search policy (R-013, NCMD-60): which paths answer a Root query. The local File index is
//! asked first, Windows Search only when it has fewer than `SPARSE_THRESHOLD` hits or the query
//! starts with `ws:`. The `/ext` and `kind:` filter is parsed once here. The Windows Search side is
//! the `Backend` port; naobi-app implements it with a child process, tests with a fake.
use crate::file_index::FileIndex;
use crate::providers::files::{
    classify_query, merge_paths, parse_file_filter, path_matches_extensions, FileQuery,
    ParsedFileFilter, LIMIT, SPARSE_THRESHOLD,
};

/// What a search can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// Windows Search is not there to ask.
    Unavailable,
    /// No answer in time: the rows are dropped.
    Timeout,
    /// The query failed or the child died.
    Failed,
}

/// Where the answers come from: the child in the app, a fake in the tests.
pub trait Backend {
    fn service_running(&self) -> bool;
    fn query(&mut self, text: &str) -> Result<Vec<String>, Failure>;
    /// Lets go of what a quiet period no longer needs.
    fn stop(&mut self);
    /// True while there is something `stop` would let go of.
    fn running(&self) -> bool;
}

/// What the worker found for one request.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    pub paths: Vec<String>,
    /// The state of the "File search unavailable" row; None leaves it as it was.
    pub unavailable: Option<bool>,
}

pub fn answer(backend: &mut dyn Backend, text: &str) -> Answer {
    if !backend.service_running() {
        return Answer {
            paths: Vec::new(),
            unavailable: Some(true),
        };
    }
    match backend.query(text) {
        Ok(paths) => Answer {
            paths,
            unavailable: Some(false),
        },
        Err(Failure::Unavailable) => Answer {
            paths: Vec::new(),
            unavailable: Some(true),
        },
        Err(Failure::Timeout | Failure::Failed) => Answer {
            paths: Vec::new(),
            unavailable: None,
        },
    }
}

/// The Windows Search half of a query: `q` is asked as is when there is no filter, the filter's
/// remaining terms are asked and the answer narrowed to its extensions otherwise, and a filter with
/// no terms asks nothing.
fn ask_windows_search(backend: &mut dyn Backend, q: &str, filter: &ParsedFileFilter) -> Answer {
    if filter.extensions.is_empty() {
        answer(backend, q)
    } else if filter.query.is_empty() {
        Answer {
            paths: Vec::new(),
            unavailable: Some(false),
        }
    } else {
        let mut ans = answer(backend, &filter.query);
        ans.paths
            .retain(|p| path_matches_extensions(p, &filter.extensions));
        ans
    }
}

/// Routes `text` through `local` File index first, falling back to `backend` when sparse (`< 5`)
/// or explicitly prefixed with `ws:`. Calls `emit_early` immediately when sparse local hits exist
/// before waiting on Windows Search. The `/ext` and `kind:` filter is parsed here, once, and every
/// returned path already matches it.
pub fn route_answer(
    local: Option<&FileIndex>,
    backend: &mut dyn Backend,
    text: &str,
    mut emit_early: impl FnMut(Vec<String>),
) -> Answer {
    match classify_query(text) {
        None => Answer {
            paths: Vec::new(),
            unavailable: None,
        },
        Some(FileQuery::WindowsSearch(q)) => ask_windows_search(backend, q, &parse_file_filter(q)),
        Some(FileQuery::Local(q)) => {
            let filter = parse_file_filter(q);
            let Some(idx) = local else {
                return ask_windows_search(backend, q, &filter);
            };
            let local_paths = idx.search_filter(&filter, LIMIT).unwrap_or_default();
            if local_paths.len() >= SPARSE_THRESHOLD
                || !backend.service_running()
                || (!filter.extensions.is_empty() && filter.query.is_empty())
            {
                return Answer {
                    paths: local_paths,
                    unavailable: Some(false),
                };
            }
            if !local_paths.is_empty() {
                emit_early(local_paths.clone());
            }
            let ws_q = if filter.extensions.is_empty() {
                q
            } else {
                filter.query.as_str()
            };
            let merged = match backend.query(ws_q) {
                Ok(mut ws_paths) => {
                    ws_paths.retain(|p| path_matches_extensions(p, &filter.extensions));
                    merge_paths(local_paths, ws_paths, LIMIT)
                }
                Err(_) => local_paths,
            };
            Answer {
                paths: merged,
                unavailable: Some(false),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        service: bool,
        result: Result<Vec<String>, Failure>,
        asked: Vec<String>,
    }

    impl Backend for Fake {
        fn service_running(&self) -> bool {
            self.service
        }
        fn query(&mut self, text: &str) -> Result<Vec<String>, Failure> {
            self.asked.push(text.to_owned());
            self.result.clone()
        }
        fn stop(&mut self) {}
        fn running(&self) -> bool {
            false
        }
    }

    fn fake(service: bool, result: Result<Vec<String>, Failure>) -> Fake {
        Fake {
            service,
            result,
            asked: Vec::new(),
        }
    }

    // @R-013
    #[test]
    fn r013_search_disabled_shows_unavailable_row() {
        // The service is stopped: no query is made, the row shows.
        let mut stopped = fake(false, Ok(vec!["C:\\a".into()]));
        let a = answer(&mut stopped, "a");
        assert_eq!((a.paths.len(), a.unavailable), (0, Some(true)));
        assert!(stopped.asked.is_empty());
        // The child says the provider is not there.
        let a = answer(&mut fake(true, Err(Failure::Unavailable)), "a");
        assert_eq!((a.paths.len(), a.unavailable), (0, Some(true)));
        // An answer clears the row.
        let a = answer(&mut fake(true, Ok(vec!["C:\\a.txt".into()])), "a");
        assert_eq!(
            (a.paths, a.unavailable),
            (vec!["C:\\a.txt".to_owned()], Some(false))
        );
        // A slow or failed query drops the rows and leaves the row as it was.
        for failure in [Failure::Timeout, Failure::Failed] {
            let a = answer(&mut fake(true, Err(failure)), "a");
            assert_eq!((a.paths.len(), a.unavailable), (0, None));
        }
    }

    fn seeded_index(names: &[&str]) -> (std::path::PathBuf, FileIndex) {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "naobi-launcher-file-search-{}-{id}",
            std::process::id(),
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        for name in names {
            std::fs::write(dir.join(name), "x").expect("write");
        }
        let mut idx = FileIndex::open_in_memory().expect("idx");
        idx.sync_roots(std::slice::from_ref(&dir), &[])
            .expect("sync");
        (dir, idx)
    }

    // @R-013
    #[test]
    fn r013_local_index_serves_without_spawning_child_when_enough_hits() {
        let (dir, idx) = seeded_index(&[
            "note0.txt",
            "note1.txt",
            "note2.txt",
            "note3.txt",
            "note4.txt",
            "note5.txt",
        ]);
        let mut backend = fake(true, Ok(vec![r"C:\ws\other.txt".into()]));
        let mut early = Vec::new();
        let a = route_answer(Some(&idx), &mut backend, "note", |p| early = p);
        assert_eq!(a.paths.len(), 6);
        assert_eq!(a.unavailable, Some(false));
        assert!(backend.asked.is_empty(), "Windows Search was not queried");
        assert!(early.is_empty(), "no duplicate emit when >= threshold");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // @R-013
    #[test]
    fn r013_sparse_local_hits_fall_back_and_merge_with_windows_search() {
        let (dir, idx) = seeded_index(&["alpha1.txt", "alpha2.txt"]);
        let local1 = dir.join("alpha1.txt").to_string_lossy().into_owned();
        let local2 = dir.join("alpha2.txt").to_string_lossy().into_owned();
        let mut backend = fake(true, Ok(vec![local1.clone(), r"C:\ws\alpha3.txt".into()]));
        let mut early = Vec::new();
        let a = route_answer(Some(&idx), &mut backend, "alpha", |p| early = p);
        assert_eq!(early, vec![local1.clone(), local2.clone()]);
        assert_eq!(backend.asked, vec!["alpha"]);
        assert_eq!(
            a.paths,
            vec![local1.clone(), local2.clone(), r"C:\ws\alpha3.txt".into()]
        );
        assert_eq!(a.unavailable, Some(false));

        // When Windows Search is stopped, sparse local hits remain available without Unavailable row.
        let mut stopped = fake(false, Ok(vec![]));
        let a = route_answer(Some(&idx), &mut stopped, "alpha", |_| {});
        assert_eq!(a.paths, vec![local1, local2]);
        assert_eq!(a.unavailable, Some(false));

        // Without local index and stopped Windows Search, Unavailable row shows.
        let a = route_answer(None, &mut stopped, "alpha", |_| {});
        assert!(a.paths.is_empty());
        assert_eq!(a.unavailable, Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // @R-013
    #[test]
    fn r013_ws_prefix_bypasses_local_index_and_strips_prefix() {
        let (dir, idx) = seeded_index(&[
            "ws0.txt", "ws1.txt", "ws2.txt", "ws3.txt", "ws4.txt", "ws5.txt",
        ]);
        let mut backend = fake(true, Ok(vec![r"C:\System\ws_hit.txt".into()]));
        let a = route_answer(Some(&idx), &mut backend, "ws:ws", |_| {});
        assert_eq!(backend.asked, vec!["ws"]);
        assert_eq!(a.paths, vec![r"C:\System\ws_hit.txt"]);
        assert_eq!(a.unavailable, Some(false));

        let mut blank = fake(true, Ok(vec![]));
        let a = route_answer(Some(&idx), &mut blank, "ws:   ", |_| {});
        assert!(blank.asked.is_empty());
        assert!(a.paths.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // @R-013
    #[test]
    fn r013_every_answered_path_already_matches_the_extension_filter() {
        let (dir, idx) = seeded_index(&["budget1.pdf", "budget1.png"]);
        let ws = vec![
            r"C:\ws\budget2.png".to_owned(),
            r"C:\ws\budget3.PDF".to_owned(),
        ];
        // Local index plus Windows Search (sparse local hits).
        let mut backend = fake(true, Ok(ws.clone()));
        let a = route_answer(Some(&idx), &mut backend, "/pdf budget", |_| {});
        assert_eq!(backend.asked, vec!["budget"]);
        assert_eq!(a.paths.len(), 2);
        assert!(a.paths.iter().all(|p| p.to_lowercase().ends_with(".pdf")));
        // Without a local index, and through `ws:`.
        for (local, text) in [(None, "kind:doc budget"), (Some(&idx), "ws:/pdf budget")] {
            let a = route_answer(local, &mut fake(true, Ok(ws.clone())), text, |_| {});
            assert_eq!(a.paths, vec![r"C:\ws\budget3.PDF".to_owned()], "{text}");
        }
        // A query of only `/ext` asks Windows Search nothing.
        let mut backend = fake(true, Ok(ws));
        let a = route_answer(None, &mut backend, "/pdf", |_| {});
        assert!(backend.asked.is_empty());
        assert_eq!((a.paths.len(), a.unavailable), (0, Some(false)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
