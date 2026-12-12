//! Reports use the same source tree and conversion rules for every client.
use aep_core::convert::{ConvertError, NoteCode, convert};
use aep_core::report::{Severity, convert_with_report, preflight};
use aep_core::riff::{Node, RiffFile};

fn chunk(id: [u8; 4], bytes: &[u8]) -> Node {
    Node::Chunk {
        id,
        data: bytes.to_vec(),
    }
}

fn list(kind: [u8; 4], children: Vec<Node>) -> Node {
    Node::List { kind, children }
}

fn project(extra: Vec<Node>) -> Vec<u8> {
    let mut children = vec![chunk(*b"head", &[0, 98, 0, 6, 0x0f, 0x18, 6, 78])];
    children.extend(extra);
    RiffFile {
        form: *b"Egg!",
        children,
        trailer: vec![],
    }
    .to_bytes()
}

#[test]
fn preflight_and_conversion_classify_the_same_changes() {
    // All four parameters belong to one light; the unit is properties.
    let mut extra = vec![
        chunk(*b"tdmn", b"ADBE3D Mat Rand Offset"),
        list(*b"tdbs", vec![]),
        chunk(*b"ofl2", &[]),
        chunk(*b"elab", &[]),
        chunk(*b"tdmn", b"ADBE Shadow Color"),
        list(*b"tdbs", vec![]),
        chunk(*b"ldta", &[0; 164]),
        chunk(*b"blsi", &[]),
        list(*b"tdbs", vec![]),
    ];
    for name in [
        "ADBE Light Env Atom",
        "ADBE Light Backgd Visible",
        "ADBE Light Backgd Opacity",
        "ADBE Light Backgd Blur",
    ] {
        extra.extend([chunk(*b"tdmn", name.as_bytes()), list(*b"tdbs", vec![])]);
    }
    let bytes = project(extra);
    let report = preflight(&bytes, 22);
    let (result, written) = convert_with_report(&bytes, 22).unwrap();
    assert_eq!(report, written);
    assert_eq!(result, convert(&bytes, 22).unwrap());
    assert!(report.experimental && !report.blocked);
    assert_eq!(report.change_count(), 5);
    assert_eq!(
        report
            .notes
            .iter()
            .map(|n| (n.code, n.severity, n.count))
            .collect::<Vec<_>>(),
        vec![
            ("3d-material-removed", Severity::Warn, Some(1)),
            ("newer-data-removed", Severity::Change, Some(2)),
            ("shadow-color-removed", Severity::Warn, Some(1)),
            ("layer-records-shortened", Severity::Info, Some(1)),
            ("light-environment-removed", Severity::Warn, Some(4)),
            ("layer-style-option-removed", Severity::Warn, Some(1)),
        ]
    );

    let to24 = preflight(&bytes, 24);
    assert!(!to24.experimental);
    assert_eq!(to24.change_count(), 2);
    assert_eq!(to24.notes, report.notes[..2]);
}

#[test]
fn effects_are_read_before_removing_newer_nodes() {
    let mut header = vec![0; 16];
    header[4..8].copy_from_slice(&98u32.to_be_bytes());
    let bytes = RiffFile {
        form: *b"FaFX",
        children: vec![
            chunk(*b"head", &header),
            list(*b"GdV2", vec![chunk(*b"tdmn", b"ADBE Contour Paint")]),
        ],
        trailer: vec![],
    }
    .to_bytes();
    let report = preflight(&bytes, 24);
    assert_eq!(report.change_count(), 2);
    let missing = &report.notes[1];
    assert_eq!(missing.severity, Severity::Warn);
    assert_eq!(missing.code, "effects-removed");
    assert_eq!(missing.names, ["Contour Paint"]);
    assert_eq!(missing.year, Some("2024"));
}

#[test]
fn preserved_plugins_and_experimental_status_do_not_count_as_changes() {
    let bytes = project(vec![list(
        *b"EfdG",
        vec![list(*b"EfDf", vec![chunk(*b"tdmn", b"Vendor Plugin")])],
    )]);
    let report = preflight(&bytes, 25);
    assert!(report.experimental);
    assert_eq!(report.change_count(), 0);
    assert_eq!(report.notes.len(), 1);
    let plugin = &report.notes[0];
    assert_eq!(plugin.severity, Severity::Info);
    assert_eq!(plugin.code, "plugins-kept");
    assert_eq!(plugin.names, ["Vendor Plugin"]);
}

#[test]
fn blockers_are_not_written() {
    let mut data = [0; 164];
    data[163] = 4;
    let bytes = project(vec![list(*b"Layr", vec![chunk(*b"ldta", &data)])]);
    let report = preflight(&bytes, 22);
    assert!(report.blocked);
    assert_eq!(report.change_count(), 0);
    assert_eq!(report.notes[0].severity, Severity::Block);
    assert_eq!(report.notes[0].code, NoteCode::MatteNotAdjacent.as_str());
    assert!(matches!(
        convert_with_report(&bytes, 22),
        Err(ConvertError::Blocked(_))
    ));
    for (bytes, target, code) in [
        (&bytes[..], 27, "unsupported-target"),
        (&bytes[..], 256 + 24, "unsupported-target"),
        (&b"bad"[..], 24, "damaged"),
    ] {
        let report = preflight(bytes, target);
        assert!(report.blocked);
        assert_eq!(report.change_count(), 0);
        assert_eq!(report.notes[0].code, code);
        assert_eq!(report.notes[0].count, None);
    }
}
