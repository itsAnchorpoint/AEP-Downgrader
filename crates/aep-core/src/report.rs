//! Conversion findings shared by the desktop, command line and website.
//! Codes are stable identifiers. Clients translate text and encode their own wire format.

use crate::compat::{self, Status};
use crate::convert::{Analysis, ConvertError, Converted, NoteCode, analyze};
use crate::effects;
use crate::version::release_name;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Technical bookkeeping or preserved plug-ins.
    Info,
    /// New-format data discarded, with no known specific property loss.
    Change,
    /// Removed properties or effects unavailable in the target.
    Warn,
    /// The requested copy cannot be written.
    Block,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Change => "change",
            Self::Warn => "warn",
            Self::Block => "block",
        }
    }
}

impl NoteCode {
    pub fn severity(self) -> Severity {
        match self {
            Self::Material3dRemoved
            | Self::ShadowColorRemoved
            | Self::LightEnvironmentRemoved
            | Self::LayerStyleOptionRemoved => Severity::Warn,
            Self::NewerDataRemoved => Severity::Change,
            Self::LayerRecordsShortened => Severity::Info,
            Self::MatteNotAdjacent => Severity::Block,
        }
    }
}

impl ConvertError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Blocked(notes) => notes
                .iter()
                .find(|n| n.code.is_blocker())
                .map_or("structure-not-understood", |n| n.code.as_str()),
            Self::NotADowngrade { .. } => "not-a-downgrade",
            Self::UnsupportedTarget { .. } => "unsupported-target",
            Self::UnknownSource { format } if format.major < 94 => "not-a-downgrade",
            Self::UnknownSource { .. } => "unsupported-source",
            Self::NotRoundTrip => "structure-not-understood",
            Self::Unreadable(_) | Self::NoHead | Self::NotAProject(_) => "damaged",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub code: &'static str,
    /// Records, properties or effect names, depending on the rule.
    pub count: Option<u32>,
    pub names: Vec<String>,
    /// Release in which the named effects will be missing.
    pub year: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub blocked: bool,
    pub experimental: bool,
    pub notes: Vec<Finding>,
}

impl Report {
    /// Count change categories, not individual records or target status.
    pub fn change_count(&self) -> usize {
        self.notes
            .iter()
            .filter(|note| matches!(note.severity, Severity::Change | Severity::Warn))
            .count()
    }

    /// A failed preflight with no available project analysis.
    pub fn failure(target: u32, code: &'static str) -> Self {
        Self {
            blocked: true,
            experimental: u8::try_from(target).is_ok_and(experimental),
            notes: vec![Finding {
                severity: Severity::Block,
                code,
                count: None,
                names: vec![],
                year: None,
            }],
        }
    }
}

fn experimental(target: u8) -> bool {
    compat::target(target).is_some_and(|t| t.status == Status::Experimental)
}

fn prepare(input: &[u8], target: u8) -> Result<(Analysis, Report), ConvertError> {
    let (analysis, effects) = analyze(input, target, |file| effects::report(file, target))?;
    let mut notes: Vec<_> = analysis
        .notes
        .iter()
        .map(|n| Finding {
            severity: n.code.severity(),
            code: n.code.as_str(),
            count: Some(n.count),
            names: vec![],
            year: None,
        })
        .collect();
    if !effects.missing.is_empty() {
        notes.push(Finding {
            severity: Severity::Warn,
            code: "effects-removed",
            count: Some(effects.missing.len() as u32),
            names: effects.missing.into_iter().map(|e| e.name).collect(),
            year: release_name(target),
        });
    }
    if !effects.third_party.is_empty() {
        notes.push(Finding {
            severity: Severity::Info,
            code: "plugins-kept",
            count: Some(effects.third_party.len() as u32),
            names: effects.third_party.into_iter().map(|e| e.name).collect(),
            year: None,
        });
    }
    let report = Report {
        blocked: analysis.blocked(),
        experimental: experimental(target),
        notes,
    };
    Ok((analysis, report))
}

/// Check the source round trip and every conversion rule, without producing output bytes.
pub fn preflight(input: &[u8], target: u32) -> Report {
    let Ok(major) = u8::try_from(target) else {
        return Report::failure(target, "unsupported-target");
    };
    match prepare(input, major) {
        Ok((_, report)) => report,
        Err(error) => Report::failure(target, error.code()),
    }
}

/// Produce the copy and the same findings as preflight in a single pass.
pub fn convert_with_report(input: &[u8], target: u8) -> Result<(Converted, Report), ConvertError> {
    let (analysis, report) = prepare(input, target)?;
    Ok((analysis.finish()?, report))
}
