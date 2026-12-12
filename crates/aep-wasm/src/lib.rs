//! `aep-core` for the website: the "check a file" section identifies a dropped file in the browser,
//! with the same rules as the app (`apps/desktop/src-tauri/src/inspect.rs`). Nothing leaves the page.
//!
//! A plain C ABI, no `wasm-bindgen`, so the site needs no build tool for it:
//!
//! 1. `alloc(len)` returns a buffer in WebAssembly memory; the page copies the first bytes of the file
//!    there (64 KiB is enough, see [`aep_core::inspect`]).
//! 2. `inspect(ptr, len)` frees that buffer and describes the file as JSON (see [`describe`]);
//!    `result_ptr()` and `result_len()` say where the UTF-8 text is. It stays valid until the next call.
//! 3. For the report, the page copies the whole file into a buffer from `alloc` and calls
//!    `preflight(ptr, len, target)`: the same notes the app shows before converting (see [`report`]).
//!    No converted bytes are produced; only the app writes a copy.

use std::cell::RefCell;

use aep_core::compat;
use aep_core::inspect::{FileKind, inspect as inspect_prefix};
use aep_core::report::Finding;
use aep_core::version::{
    AppVersion, FormatVersion, NEWEST_KNOWN_FORMAT, NEWEST_KNOWN_MAJOR, Platform,
    release_for_format, release_name,
};

thread_local! {
    static RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// A buffer of `len` bytes for the page to fill. [`inspect`] takes it back.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// Describe the `len` bytes at `ptr` (a buffer from [`alloc`] of that size, which this frees).
///
/// # Safety
/// `ptr` must come from `alloc(len)` with the same `len`, filled with `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn inspect(ptr: *mut u8, len: usize) {
    // SAFETY: the caller passes a buffer from `alloc(len)` that it filled completely.
    let bytes = unsafe { Vec::from_raw_parts(ptr, len, len) };
    let json = describe(&bytes);
    RESULT.with(|r| *r.borrow_mut() = json.into_bytes());
}

/// The report for converting the `len` bytes at `ptr` (a buffer from [`alloc`], which this frees)
/// to After Effects `target` (a major: 22 to 26).
///
/// # Safety
/// As for [`inspect`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn preflight(ptr: *mut u8, len: usize, target: u32) {
    // SAFETY: the caller passes a buffer from `alloc(len)` that it filled completely.
    let bytes = unsafe { Vec::from_raw_parts(ptr, len, len) };
    let json = report(&bytes, target);
    RESULT.with(|r| *r.borrow_mut() = json.into_bytes());
}

/// Where the last [`inspect`] result starts.
#[unsafe(no_mangle)]
pub extern "C" fn result_ptr() -> *const u8 {
    RESULT.with(|r| r.borrow().as_ptr())
}

/// Length in bytes of the last [`inspect`] result.
#[unsafe(no_mangle)]
pub extern "C" fn result_len() -> usize {
    RESULT.with(|r| r.borrow().len())
}

/// The file as JSON, from a prefix of its bytes:
///
/// ```text
/// {"kind":"project"|"preset"|"xml"|"sidecar"|"unknown",
///  "problem":null|"not-ae-file"|"xml-project"|"sidecar"|"damaged"|"too-new",
///  "version":null|{"major":27,"minor":0,"patch":0,"build":78,"platform":"mac-arm","release":true,"name":"2027"},
///  "format":null|{"major":98,"minor":6},
///  "release":null|"2027",
///  "targets":[{"major":26,"name":"2026","status":"experimental"}, …]}
/// ```
///
/// `release` names the After Effects release the file comes from (for a preset, from its format).
/// `targets` lists the versions it can be converted to, newest first, with their status from
/// [`aep_core::compat`]; it is empty when there is a problem.
pub fn describe(prefix: &[u8]) -> String {
    let found = inspect_prefix(prefix);
    let mut out = Json::default();
    match found.kind {
        FileKind::Project => {
            out.kind = "project";
            match found.head {
                Some(head) => {
                    out.version = Some(head.app);
                    out.format = Some(head.format);
                    out.release = release_name(head.app.major());
                    if head.app.major() > NEWEST_KNOWN_MAJOR
                        || head.format.major > NEWEST_KNOWN_FORMAT
                    {
                        out.problem = Some("too-new");
                    }
                }
                None => out.problem = Some("damaged"),
            }
        }
        FileKind::Preset => {
            out.kind = "preset";
            match found.preset_format {
                Some(format) => {
                    out.format = Some(format);
                    out.release = release_for_format(format.major);
                    if format.major > NEWEST_KNOWN_FORMAT {
                        out.problem = Some("too-new");
                    }
                }
                None => out.problem = Some("damaged"),
            }
        }
        FileKind::XmlProject => {
            out.kind = "xml";
            out.problem = Some("xml-project");
        }
        FileKind::AppleDouble => {
            out.kind = "sidecar";
            out.problem = Some("sidecar");
        }
        FileKind::Unknown => {
            out.kind = "unknown";
            out.problem = Some("not-ae-file");
        }
    }
    if let Some(format) = out.format
        && out.problem.is_none()
    {
        out.targets = compat::targets_for_format(format)
            .into_iter()
            .map(|t| (t.ae_major, t.status.as_str()))
            .collect();
    }
    out.to_string()
}

/// The desktop preflight schema. The core decides severity, change counts
/// and compatibility; this adapter only encodes JSON.
pub fn report(bytes: &[u8], target: u32) -> String {
    let report = aep_core::report::preflight(bytes, target);
    let notes: Vec<_> = report.notes.iter().map(finding_json).collect();
    format!(
        r#"{{"target":{target},"blocked":{},"experimental":{},"changeCount":{},"notes":[{}]}}"#,
        report.blocked,
        report.experimental,
        report.change_count(),
        notes.join(",")
    )
}

fn finding_json(note: &Finding) -> String {
    let mut params = Vec::new();
    if let Some(count) = note.count {
        params.push(format!(r#""count":{count}"#));
    }
    if !note.names.is_empty() {
        let names: Vec<_> = note.names.iter().map(|name| json_string(name)).collect();
        params.push(format!(r#""names":[{}]"#, names.join(",")));
    }
    if let Some(year) = note.year {
        params.push(format!(r#""year":{}"#, json_string(year)));
    }
    format!(
        r#"{{"severity":"{}","code":"{}","params":{{{}}}}}"#,
        note.severity.as_str(),
        note.code,
        params.join(",")
    )
}

/// `text` as a JSON string literal. Effect names come from the file, so anything may be in them.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn platform(app: AppVersion) -> &'static str {
    match app.platform() {
        Platform::Windows => "windows",
        Platform::MacIntel => "mac-intel",
        Platform::MacArm => "mac-arm",
        Platform::Unknown(_) => "unknown",
    }
}

#[derive(Default)]
struct Json {
    kind: &'static str,
    problem: Option<&'static str>,
    version: Option<AppVersion>,
    format: Option<FormatVersion>,
    release: Option<&'static str>,
    targets: Vec<(u8, &'static str)>,
}

/// A string from the fixed vocabulary above or a release name: no characters that need escaping.
fn quoted(s: Option<&str>) -> String {
    s.map_or_else(|| "null".to_string(), |s| format!("\"{s}\""))
}

impl std::fmt::Display for Json {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let version = self.version.map_or_else(
            || "null".to_string(),
            |v| {
                format!(
                    "{{\"major\":{},\"minor\":{},\"patch\":{},\"build\":{},\"platform\":\"{}\",\"release\":{},\"name\":{}}}",
                    v.major(),
                    v.minor(),
                    v.patch(),
                    v.build(),
                    platform(v),
                    v.is_release(),
                    quoted(release_name(v.major())),
                )
            },
        );
        let format = self.format.map_or_else(
            || "null".to_string(),
            |v| format!("{{\"major\":{},\"minor\":{}}}", v.major, v.minor),
        );
        let targets: Vec<String> = self
            .targets
            .iter()
            .map(|(major, status)| {
                format!(
                    "{{\"major\":{major},\"name\":{},\"status\":\"{status}\"}}",
                    quoted(release_name(*major))
                )
            })
            .collect();
        write!(
            f,
            "{{\"kind\":\"{}\",\"problem\":{},\"version\":{version},\"format\":{format},\"release\":{},\"targets\":[{}]}}",
            self.kind,
            quoted(self.problem),
            quoted(self.release),
            targets.join(",")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(name);
        let bytes = std::fs::read(path).expect("fixture");
        bytes[..bytes.len().min(64 * 1024)].to_vec()
    }

    #[test]
    fn a_2026_project_lists_older_targets() {
        let json = describe(&fixture("TEST26-x.aep"));
        assert!(
            json.starts_with("{\"kind\":\"project\",\"problem\":null,"),
            "{json}"
        );
        assert!(json.contains("\"name\":\"2026\""), "{json}");
        assert!(json.contains("\"targets\":[{\"major\":25,"), "{json}");
        assert!(
            json.contains("{\"major\":24,\"name\":\"2024\",\"status\":\"verified\"}"),
            "{json}"
        );
        assert!(
            json.contains("{\"major\":22,\"name\":\"2022\",\"status\":\"experimental\"}"),
            "{json}"
        );
    }

    #[test]
    fn a_2022_project_has_no_targets() {
        let json = describe(&fixture("TEST22-x.aep"));
        assert!(json.contains("\"problem\":null"), "{json}");
        assert!(json.ends_with("\"targets\":[]}"), "{json}");
    }

    #[test]
    fn other_files_say_what_they_are() {
        assert!(describe(b"hello").contains("\"problem\":\"not-ae-file\""));
        assert!(
            describe(&[0x00, 0x05, 0x16, 0x07, 0, 2, 0, 0]).contains("\"problem\":\"sidecar\"")
        );
        assert!(
            describe(b"<?xml version=\"1.0\"?><AfterEffectsProject").contains("\"kind\":\"xml\"")
        );
    }

    #[test]
    fn the_report_matches_the_app() {
        let full = |name: &str| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures")
                .join(name);
            std::fs::read(path).expect("fixture")
        };
        let to24 = report(&full("TEST26-x.aep"), 24);
        assert!(
            to24.starts_with("{\"target\":24,\"blocked\":false,"),
            "{to24}"
        );
        assert!(!to24.contains("experimental-target"), "{to24}");
        let to23 = report(&full("TEST26-x.aep"), 23);
        assert!(to23.contains("\"experimental\":true"), "{to23}");
        assert!(!to23.contains("experimental-target"), "{to23}");
        let same = report(&full("TEST24-x.aep"), 24);
        assert!(same.contains("\"code\":\"not-a-downgrade\""), "{same}");
        assert!(report(b"nope", 24).contains("\"blocked\":true"));
    }

    #[test]
    fn unsupported_formats_do_not_advertise_targets() {
        use aep_core::riff::{Node, RiffFile};
        for (form, data, problem) in [
            (*b"Egg!", vec![0, 99, 0, 6, 0x0f, 0x18, 6, 78], "too-new"),
            (
                *b"FaFX",
                vec![0, 0, 0, 3, 0, 1, 0, 98, 0, 0, 0, 6],
                "damaged",
            ),
        ] {
            let bytes = RiffFile {
                form,
                children: vec![Node::Chunk { id: *b"head", data }],
                trailer: vec![],
            }
            .to_bytes();
            let text = describe(&bytes);
            assert!(
                text.contains(&format!(r#""problem":"{problem}""#)),
                "{text}"
            );
            assert!(text.contains(r#""targets":[]"#), "{text}");
        }
    }

    #[test]
    fn properties_are_changes_but_status_is_not() {
        let input = include_bytes!("../../../tests/fixtures/TEST24-x.aep");
        let text = report(input, 23);
        assert!(text.contains(r#""changeCount":1"#), "{text}");
        assert!(
            text.contains(
                r#""severity":"warn","code":"shadow-color-removed","params":{"count":2}"#
            ),
            "{text}"
        );
        assert!(text.contains(r#""experimental":true"#), "{text}");
        assert!(!text.contains("experimental-target"), "{text}");
    }

    #[test]
    fn projects_templates_and_presets_list_only_older_targets() {
        use aep_core::riff::{Node, RiffFile};
        for major in 22..=27u32 {
            for preset in [false, true] {
                // Both AEP and AET use Egg! and the same project header.
                let format = major + 71;
                let mut data = vec![0; 16];
                if preset {
                    data[..4].copy_from_slice(&3u32.to_be_bytes());
                    data[4..8].copy_from_slice(&format.to_be_bytes());
                } else {
                    data[..2].copy_from_slice(&(format as u16).to_be_bytes());
                    let word = (major >> 3) << 26 | (major & 7) << 19 | 0x03000600;
                    data[4..8].copy_from_slice(&word.to_be_bytes());
                }
                let bytes = RiffFile {
                    form: if preset { *b"FaFX" } else { *b"Egg!" },
                    children: vec![Node::Chunk { id: *b"head", data }],
                    trailer: vec![],
                }
                .to_bytes();
                let json = describe(&bytes);
                // Format 93 is shared with older releases: no unambiguous preset year.
                let release = if preset && major == 22 {
                    "null".to_owned()
                } else {
                    format!(r#""20{major}""#)
                };
                assert!(
                    json.contains(&format!(r#""release":{release},"targets":["#)),
                    "{json}"
                );
                let targets = json.split_once(r#""targets":["#).unwrap().1;
                for target in 22..=26 {
                    assert_eq!(
                        targets.contains(&format!(r#""major":{target},"#)),
                        target < major,
                        "{json}"
                    );
                    assert_eq!(
                        report(&bytes, target).contains(r#""blocked":false"#),
                        target < major
                    );
                }
            }
        }
    }

    #[test]
    fn names_are_escaped() {
        assert_eq!(json_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\u000a\"");
    }

    #[test]
    fn the_abi_round_trips() {
        let bytes = fixture("TEST24-x.aep");
        let ptr = alloc(bytes.len());
        // SAFETY: `ptr` has room for `bytes.len()` bytes and `inspect` takes it back.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            inspect(ptr, bytes.len());
        }
        // SAFETY: the result lives until the next call.
        let out = unsafe { std::slice::from_raw_parts(result_ptr(), result_len()) };
        let text = std::str::from_utf8(out).expect("utf-8");
        assert!(text.contains("\"name\":\"2024\""), "{text}");
    }
}
