//! Glue between the commands and `aep-core`: targets, preflight reports and
//! the conversion of one file. Free of Tauri types so it can be tested directly.

use crate::models::*;
use crate::output::{Destination, Outcome, Reservations};
use aep_core::compat;
use aep_core::convert::{convert, ConvertError, Converted};
use aep_core::report::{self, Finding, Report};
use aep_core::version::release_name;
use serde_json::{json, Map};
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;

const MAX_PARALLEL: usize = 4;

/// The targets the app offers, newest first, straight from the core crate's table
/// so the app, the command line and the documentation cannot disagree.
pub fn list_targets() -> Vec<TargetInfo> {
    compat::TARGETS
        .iter()
        .map(|t| TargetInfo {
            major: u32::from(t.ae_major),
            name: release_name(t.ae_major).map_or_else(
                || (2000 + u32::from(t.ae_major)).to_string(),
                str::to_string,
            ),
            status: t.status.as_str(),
        })
        .collect()
}

fn run_core(bytes: &[u8], target: u32) -> Result<Converted, ConvertError> {
    let major =
        u8::try_from(target).map_err(|_| ConvertError::UnsupportedTarget { ae_major: u8::MAX })?;
    convert(bytes, major)
}

fn wire_note(finding: Finding) -> Note {
    let mut params = Map::new();
    if let Some(count) = finding.count {
        params.insert("count".into(), json!(count));
    }
    if !finding.names.is_empty() {
        params.insert("names".into(), json!(finding.names));
    }
    if let Some(year) = finding.year {
        params.insert("year".into(), json!(year));
    }
    Note {
        severity: finding.severity.as_str(),
        code: finding.code,
        params,
    }
}

pub fn preflight(path: &str, target: u32) -> Preflight {
    let report = match fs::read(path) {
        Ok(bytes) => report::preflight(&bytes, target),
        Err(_) => Report::failure(target, "unreadable"),
    };
    Preflight {
        target,
        blocked: report.blocked,
        experimental: report.experimental,
        change_count: report.change_count(),
        notes: report.notes.into_iter().map(wire_note).collect(),
    }
}

fn convert_job(job: &Job, dest: Destination, batch: &Reservations, policy: &OnExists) -> Outcome {
    let Ok(bytes) = fs::read(&job.path) else {
        return Outcome::Failed("unreadable");
    };
    match run_core(&bytes, job.target) {
        Ok(done) => dest.write(batch, policy, &done.bytes),
        Err(error) => Outcome::Failed(error.code()),
    }
}

/// Runs the jobs on up to four threads and reports each state change through `emit`. Once
/// `cancel` is set, files already converting finish (no half-written copies) and the rest are
/// reported as cancelled.
pub fn run_batch(
    jobs: Vec<Job>,
    options: &OutputOptions,
    protected_sources: &[String],
    cancel: &AtomicBool,
    emit: &(dyn Fn(ProgressEvent) + Sync),
) {
    let workers = MAX_PARALLEL.min(jobs.len());
    let mut batch = Reservations::new(&jobs, protected_sources);
    let planned = jobs
        .into_iter()
        .map(|job| {
            let dest = batch.allocate(&job, options);
            (job, dest)
        })
        .collect::<VecDeque<_>>();
    let queue = Mutex::new(planned);
    let event = |id: &str, state, output: Option<&Path>, error: Option<&str>| {
        emit(ProgressEvent {
            id: id.to_string(),
            state,
            output_path: output.map(|p| p.to_string_lossy().into_owned()),
            error_code: error.map(str::to_string),
        });
    };
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let next = queue.lock().expect("queue lock").pop_front();
                let Some((job, dest)) = next else { break };
                if cancel.load(Ordering::Relaxed) {
                    event(&job.id, ProgressState::Cancelled, None, None);
                    continue;
                }
                event(&job.id, ProgressState::Running, None, None);
                let result = match dest {
                    Ok(dest) => convert_job(&job, dest, &batch, &options.on_exists),
                    Err(outcome) => outcome,
                };
                match result {
                    Outcome::Done(path) => event(&job.id, ProgressState::Done, Some(&path), None),
                    Outcome::Skipped => event(&job.id, ProgressState::Skipped, None, None),
                    Outcome::Failed(code) => {
                        event(&job.id, ProgressState::Failed, None, Some(code))
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use aep_core::inspect::inspect;
    use std::path::PathBuf;

    fn run_job(job: &Job, options: &OutputOptions) -> Outcome {
        let mut batch = Reservations::new(std::slice::from_ref(job), &[]);
        match batch.allocate(job, options) {
            Ok(dest) => convert_job(job, dest, &batch, &options.on_exists),
            Err(outcome) => outcome,
        }
    }

    const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tests/fixtures");

    fn project_using(effects: &[&str]) -> Vec<u8> {
        use aep_core::riff::{parse, Node};
        let tdmn = |name: &str| {
            let mut data = name.as_bytes().to_vec();
            data.resize(40, 0);
            Node::Chunk { id: *b"tdmn", data }
        };
        let defs = effects
            .iter()
            .map(|e| Node::List {
                kind: *b"EfDf",
                children: vec![tdmn(e)],
            })
            .collect();
        let mut project = parse(include_bytes!("../../../../tests/fixtures/TEST26-x.aep")).unwrap();
        project.children.push(Node::List {
            kind: *b"EfdG",
            children: defs,
        });
        project.to_bytes()
    }

    fn effect_notes(bytes: &[u8], target: u32) -> Vec<Note> {
        report::preflight(bytes, target)
            .notes
            .into_iter()
            .map(wire_note)
            .collect()
    }

    #[test]
    fn effect_notes_name_missing_effects_and_plug_ins() {
        let notes = effect_notes(
            &project_using(&["ADBE Unmult", "tc Particular", "ADBE Glo2"]),
            24,
        );
        let codes: Vec<_> = notes.iter().map(|n| n.code).collect();
        assert_eq!(codes, vec!["effects-removed", "plugins-kept"]);
        assert_eq!(notes[0].params["names"], json!(["Unmult"]));
        assert_eq!(notes[0].params["year"], json!("2024"));
        assert_eq!(notes[1].params["names"], json!(["tc Particular"]));
        assert!(effect_notes(&project_using(&["ADBE Glo2"]), 24).is_empty());
    }

    fn fixture(name: &str) -> String {
        format!("{FIXTURES}/{name}")
    }

    fn options(folder: &Path, on_exists: OnExists) -> OutputOptions {
        OutputOptions {
            location: Location::Folder {
                folder: folder.to_string_lossy().into_owned(),
            },
            pattern: "{name}_AE{year}".into(),
            on_exists,
        }
    }

    fn job(path: String, target: u32) -> Job {
        Job {
            id: "job1".into(),
            path,
            target,
        }
    }

    fn done_path(outcome: Outcome) -> PathBuf {
        match outcome {
            Outcome::Done(p) => p,
            Outcome::Skipped => panic!("skipped"),
            Outcome::Failed(code) => panic!("failed: {code}"),
        }
    }

    #[test]
    fn targets_follow_the_core_table() {
        let targets = list_targets();
        let majors: Vec<_> = targets.iter().map(|t| t.major).collect();
        let table: Vec<_> = compat::TARGETS
            .iter()
            .map(|t| u32::from(t.ae_major))
            .collect();
        assert_eq!(majors, table);
        assert!(
            targets.windows(2).all(|w| w[0].major > w[1].major),
            "newest first"
        );
        assert!(targets
            .iter()
            .all(|t| t.status == "verified" || t.status == "experimental"));
        let verified: Vec<_> = targets.iter().filter(|t| t.status == "verified").collect();
        assert_eq!(verified.len(), 1);
        assert_eq!(verified[0].major, 24);
        assert_eq!(
            targets
                .iter()
                .find(|t| t.major == 25)
                .map(|t| t.name.as_str()),
            Some("2025")
        );
    }

    #[test]
    fn targets_for_a_file_are_a_subset_of_the_offered_ones() {
        let bytes = fs::read(fixture("TEST24-x.aep")).unwrap();
        let head = inspect(&bytes[..bytes.len().min(4096)])
            .head
            .expect("a project has a head");
        let offered: Vec<_> = list_targets().iter().map(|t| t.major).collect();
        let for_file = compat::targets_for(&head);
        assert!(!for_file.is_empty());
        assert!(for_file
            .iter()
            .all(|t| offered.contains(&u32::from(t.ae_major))));
    }

    #[test]
    fn preflight_reports_the_shadow_color_note() {
        let report = preflight(&fixture("TEST24-x.aep"), 23);
        assert!(!report.blocked);
        assert_eq!(report.notes.len(), 1);
        assert_eq!(report.notes[0].code, "shadow-color-removed");
        assert_eq!(report.notes[0].severity, "warn");
        assert_eq!(report.notes[0].params["count"], 2);
    }

    #[test]
    fn preflight_with_nothing_to_report() {
        let report = preflight(&fixture("TEST26-x.aep"), 24);
        assert!(!report.blocked);
        assert!(report.notes.is_empty());
    }

    #[test]
    fn preflight_for_an_experimental_target_says_so() {
        let report = preflight(&fixture("TEST26-x.aep"), 25);
        assert!(!report.blocked);
        assert!(report.experimental);
        assert_eq!(report.change_count, 0);
        assert!(report.notes.is_empty());
        assert!(!preflight(&fixture("TEST26-x.aep"), 24).experimental);
    }

    #[test]
    fn preflight_blocks_what_is_not_a_downgrade() {
        let report = preflight(&fixture("TEST22-x.aep"), 24);
        assert!(report.blocked);
        assert_eq!(report.notes[0].code, "not-a-downgrade");
    }

    #[test]
    fn preflight_of_a_missing_file_is_unreadable() {
        let report = preflight("/no/such/file.aep", 24);
        assert!(report.blocked);
        assert_eq!(report.notes[0].code, "unreadable");
    }

    #[test]
    fn preflight_of_garbage_is_damaged_and_unsupported_target_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let file = dir.join("x.aep");
        fs::write(&file, "not a project").unwrap();
        assert_eq!(
            preflight(&file.to_string_lossy(), 24).notes[0].code,
            "damaged"
        );
        assert_eq!(
            preflight(&fixture("TEST26-x.aep"), 21).notes[0].code,
            "unsupported-target"
        );
    }

    #[test]
    fn conversion_writes_a_new_file_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let source = fixture("TEST24-x.aep");
        let before = fs::read(&source).unwrap();

        let out = done_path(run_job(
            &job(source.clone(), 23),
            &options(dir, OnExists::Rename),
        ));

        assert_eq!(out, dir.join("TEST24-x_AE2023.aep"));
        let written = fs::read(&out).unwrap();
        let format = inspect(&written).head.unwrap().format;
        assert_eq!((format.major, format.minor), (94, 9));
        assert_eq!(fs::read(&source).unwrap(), before);
        let files: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files.len(), 1, "no temporary file may remain: {files:?}");
    }

    #[test]
    fn on_exists_policies() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let source = fixture("TEST24-x.aep");
        let existing = dir.join("TEST24-x_AE2023.aep");
        fs::write(&existing, "old").unwrap();

        let renamed = done_path(run_job(
            &job(source.clone(), 23),
            &options(dir, OnExists::Rename),
        ));
        assert_eq!(renamed, dir.join("TEST24-x_AE2023 (2).aep"));
        let again = done_path(run_job(
            &job(source.clone(), 23),
            &options(dir, OnExists::Rename),
        ));
        assert_eq!(again, dir.join("TEST24-x_AE2023 (3).aep"));
        assert_eq!(fs::read(&existing).unwrap(), b"old");

        assert!(matches!(
            run_job(&job(source.clone(), 23), &options(dir, OnExists::Skip)),
            Outcome::Skipped
        ));
        assert_eq!(fs::read(&existing).unwrap(), b"old");

        let replaced = done_path(run_job(
            &job(source, 23),
            &options(dir, OnExists::Overwrite),
        ));
        assert_eq!(replaced, existing);
        assert_ne!(fs::read(&existing).unwrap(), b"old");
    }

    #[test]
    fn never_writes_over_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let source = dir.join("a.aep");
        fs::copy(fixture("TEST24-x.aep"), &source).unwrap();
        let before = fs::read(&source).unwrap();
        let mut opts = options(dir, OnExists::Overwrite);
        opts.pattern = "{name}".into();
        let outcome = run_job(&job(source.to_string_lossy().into_owned(), 23), &opts);
        assert!(matches!(outcome, Outcome::Failed("would-overwrite-source")));
        assert_eq!(fs::read(&source).unwrap(), before);
    }

    #[test]
    fn a_missing_source_fails_as_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let outcome = run_job(
            &job("/no/such/file.aep".into(), 23),
            &options(dir, OnExists::Rename),
        );
        assert!(matches!(outcome, Outcome::Failed("unreadable")));
    }

    #[test]
    fn a_batch_reports_running_then_a_final_state_per_job() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let jobs = vec![
            Job {
                id: "a".into(),
                path: fixture("TEST24-x.aep"),
                target: 23,
            },
            Job {
                id: "b".into(),
                path: "/no/such/file.aep".into(),
                target: 23,
            },
        ];
        let events = Mutex::new(Vec::new());
        run_batch(
            jobs,
            &options(dir, OnExists::Rename),
            &[],
            &AtomicBool::new(false),
            &|e| events.lock().unwrap().push(e),
        );
        let events = events.into_inner().unwrap();
        let last = |id: &str| events.iter().rev().find(|e| e.id == id).unwrap().state;
        assert!(matches!(last("a"), ProgressState::Done));
        assert!(matches!(last("b"), ProgressState::Failed));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e.state, ProgressState::Running))
                .count(),
            2
        );
    }

    #[test]
    fn a_cancelled_batch_starts_nothing_more() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let jobs = vec![
            Job {
                id: "a".into(),
                path: fixture("TEST24-x.aep"),
                target: 23,
            },
            Job {
                id: "b".into(),
                path: fixture("TEST24-x.aep"),
                target: 22,
            },
        ];
        let events = Mutex::new(Vec::new());
        run_batch(
            jobs,
            &options(dir, OnExists::Rename),
            &[],
            &AtomicBool::new(true),
            &|e| events.lock().unwrap().push(e),
        );
        let events = events.into_inner().unwrap();
        assert!(events
            .iter()
            .all(|e| matches!(e.state, ProgressState::Cancelled)));
        assert_eq!(events.len(), 2);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0, "no copy written");
    }

    fn batch_results(jobs: Vec<Job>, options: &OutputOptions) -> Vec<ProgressEvent> {
        let events = Mutex::new(Vec::new());
        run_batch(jobs, options, &[], &AtomicBool::new(false), &|e| {
            if !matches!(e.state, ProgressState::Running | ProgressState::Queued) {
                events.lock().unwrap().push(e)
            }
        });
        let mut events = events.into_inner().unwrap();
        events.sort_by(|a, b| a.id.cmp(&b.id));
        events
    }

    fn source(folder: &Path, id: &str, name: &str, version: u8) -> Job {
        let path = folder.join(name);
        fs::copy(fixture(&format!("TEST{version}-x.aep")), &path).unwrap();
        Job {
            id: id.into(),
            path: path.to_string_lossy().into_owned(),
            target: 23,
        }
    }

    #[test]
    fn protects_another_source_even_when_it_will_not_convert() {
        let dir = tempfile::tempdir().unwrap();
        let a = source(dir.path(), "a", "project.aep", 26);
        let b = source(dir.path(), "b", "project_AE2023.aep", 23);
        let original = fs::read(&b.path).unwrap();
        let protected = b.path.clone();
        let events = batch_results(vec![a, b], &options(dir.path(), OnExists::Overwrite));
        assert_eq!(
            events[0].error_code.as_deref(),
            Some("would-overwrite-source")
        );
        assert!(fs::read(&protected).unwrap() == original);
    }

    #[test]
    fn two_projects_with_one_output_name_keep_queue_order_on_every_run() {
        for policy in [OnExists::Skip, OnExists::Overwrite, OnExists::Rename] {
            let folder = tempfile::tempdir().unwrap();
            let client_a = tempfile::tempdir().unwrap();
            let client_b = tempfile::tempdir().unwrap();
            let opts = options(folder.path(), policy);
            let mut count = 0;
            for pass in 0..2 {
                let jobs = vec![
                    source(client_a.path(), "a", "main.aep", 26),
                    source(client_b.path(), "b", "main.aep", 24),
                ];
                let expected: Vec<_> = jobs
                    .iter()
                    .map(|j| {
                        run_core(&fs::read(&j.path).unwrap(), j.target)
                            .unwrap()
                            .bytes
                    })
                    .collect();
                assert!(expected[0] != expected[1]);
                let events = batch_results(jobs, &opts);
                assert_eq!(events.len(), 2);
                for (i, event) in events.iter().enumerate() {
                    match opts.on_exists {
                        OnExists::Overwrite if i == 1 => {
                            assert!(matches!(event.state, ProgressState::Failed));
                            assert_eq!(event.error_code.as_deref(), Some("output-conflict"));
                        }
                        OnExists::Skip if i == 1 || pass == 1 => {
                            assert!(matches!(event.state, ProgressState::Skipped))
                        }
                        _ => {
                            assert!(matches!(event.state, ProgressState::Done));
                            let path = Path::new(event.output_path.as_ref().unwrap());
                            let n = if opts.on_exists == OnExists::Rename {
                                2 * pass + i + 1
                            } else {
                                1
                            };
                            let name = if n == 1 {
                                "main_AE2023.aep".into()
                            } else {
                                format!("main_AE2023 ({n}).aep")
                            };
                            assert_eq!(path, folder.path().join(name));
                            assert!(fs::read(path).unwrap() == expected[i]);
                            count = n;
                        }
                    }
                }
                assert_eq!(fs::read_dir(folder.path()).unwrap().count(), count);
            }
        }
    }

    #[test]
    fn preflight_wire_format_matches_the_react_and_wasm_fixture() {
        let report = preflight(&fixture("TEST24-x.aep"), 23);
        let expected: serde_json::Value =
            serde_json::from_str(include_str!("../../../../tests/fixtures/TEST24-x.23.json"))
                .unwrap();
        assert_eq!(serde_json::to_value(report).unwrap(), expected);
    }

    #[test]
    fn protected_non_job_and_its_alias_cannot_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let protected = source(dir.path(), "other", "other.aep", 23);
        let alias = dir.path().join("main_AE2023.aep");
        fs::hard_link(&protected.path, &alias).unwrap();
        for path in [alias.as_path(), Path::new(&protected.path)] {
            let job = source(dir.path(), "a", "main.aep", 26);
            let before = fs::read(&job.path).unwrap();
            let original = fs::read(&protected.path).unwrap();
            let events = Mutex::new(Vec::new());
            let mut opts = options(dir.path(), OnExists::Overwrite);
            opts.location = Location::Keyword(LocationKeyword::NextToSource);
            let source = job.path.clone();
            run_batch(
                vec![job],
                &opts,
                &[path.to_string_lossy().into_owned()],
                &AtomicBool::new(false),
                &|e| events.lock().unwrap().push(e),
            );
            let events = events.into_inner().unwrap();
            assert_eq!(
                events.last().unwrap().error_code.as_deref(),
                Some("would-overwrite-source")
            );
            assert!(fs::read(&source).unwrap() == before);
            assert!(fs::read(&protected.path).unwrap() == original);
            assert!(fs::read(&alias).unwrap() == original);
        }
    }

    #[test]
    fn when_an_external_writer_wins_neither_rename_nor_skip_clobbers_it() {
        for policy in [OnExists::Skip, OnExists::Rename] {
            let dir = tempfile::tempdir().unwrap();
            let mut opts = options(dir.path(), policy);
            let a = source(dir.path(), "a", "main.aep", 26);
            let b = source(dir.path(), "b", "main (2).aep", 24);
            opts.pattern = "output".into();
            let wanted = dir.path().join("output.aep");
            let events = Mutex::new(Vec::new());
            run_batch(vec![a, b], &opts, &[], &AtomicBool::new(false), &|e| {
                if e.id == "a" && matches!(e.state, ProgressState::Running) {
                    fs::write(&wanted, "other app").unwrap();
                }
                if !matches!(e.state, ProgressState::Running) {
                    events.lock().unwrap().push(e);
                }
            });
            assert_eq!(fs::read(&wanted).unwrap(), b"other app");
            let events = events.into_inner().unwrap();
            if opts.on_exists == OnExists::Skip {
                assert!(events
                    .iter()
                    .all(|e| matches!(e.state, ProgressState::Skipped)));
                assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
            } else {
                for e in events {
                    let path = PathBuf::from(e.output_path.unwrap());
                    let n = if e.id == "a" { 3 } else { 2 };
                    assert_eq!(path, dir.path().join(format!("output ({n}).aep")));
                }
                assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 5);
            }
        }
    }

    #[test]
    fn failed_publication_does_not_leave_a_temporary_or_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("main_AE2023.aep");
        fs::create_dir(&dest).unwrap();
        let job = source(dir.path(), "a", "main.aep", 26);
        let outcome = run_job(&job, &options(dir.path(), OnExists::Overwrite));
        assert!(matches!(outcome, Outcome::Failed("write-failed")));
        assert!(dest.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_stop_finishes_started_files_and_does_not_start_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = (0..10)
            .map(|i| source(dir.path(), &i.to_string(), &format!("{i}.aep"), 26))
            .collect();
        let events = Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        run_batch(
            jobs,
            &options(dir.path(), OnExists::Rename),
            &[],
            &cancel,
            &|e| {
                if matches!(e.state, ProgressState::Running) {
                    cancel.store(true, Ordering::Relaxed);
                }
                events.lock().unwrap().push(e);
            },
        );
        let events = events.into_inner().unwrap();
        let started = events
            .iter()
            .filter(|e| matches!(e.state, ProgressState::Running))
            .count();
        let completed = events
            .iter()
            .filter(|e| matches!(e.state, ProgressState::Done))
            .count();
        let cancelled = events
            .iter()
            .filter(|e| matches!(e.state, ProgressState::Cancelled))
            .count();
        assert!((1..=MAX_PARALLEL).contains(&started));
        assert_eq!(started, completed);
        assert_eq!(completed + cancelled, 10);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 10 + completed);
    }
}
