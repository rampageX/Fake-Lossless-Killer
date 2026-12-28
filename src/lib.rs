//! Shared detector API for native frontends. The CLI and library use the same source modules.
mod album;
mod check;
mod decode;
mod diagnostics;
mod dsd;
mod evidence;
mod i18n;
mod model;
mod output;
mod report;
mod spectrum;
mod verdict;
mod traversal;
use traversal::collect_audio_files;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Finding { Clean, Narrowed, Suspect, Upsampled, DsdPass, DsdSuspicious, KnownLossy, Unknown, Error }
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Inspection {
    pub finding: Finding,
    pub sample_rate: Option<u64>,
    pub cutoff_hz: Option<f64>,
    pub detail: String,
}
pub fn inspect(path: &Path) -> Inspection {
    let ext = path.extension().and_then(|x| x.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(ext.as_str(), "dsf" | "dff") {
        use dsd::judge::{DsdThresholds, VerdictStatus};
        return match dsd::analyze_one(path, 65536, &DsdThresholds::default(), false) {
            Ok(v) => Inspection {
                finding: match v.status {
                    VerdictStatus::Pass => Finding::DsdPass,
                    VerdictStatus::Suspicious => Finding::DsdSuspicious,
                    VerdictStatus::Unsupported => Finding::Unknown,
                },
                sample_rate: (v.sample_rate > 0).then_some(v.sample_rate),
                cutoff_hz: v.baseband_cutoff_hz,
                detail: format!("Slope {:.2} dB/oct; {}", v.noise_shaping_slope,
                    v.flags.iter().map(|f| format!("{f:?}")).collect::<Vec<_>>().join(", ")),
            },
            Err(e) => Inspection { finding: Finding::Error, sample_rate: None, cutoff_hz: None, detail: e.to_string() },
        };
    }
    use check::State;
    use verdict::Verdict;
    let o = check::analyze_file(path, spectrum::SpectrumOpts {
        peak_db: Some(65.0), threshold_mult: 10.0, diagnostics: false,
    });
    let (finding, cutoff_hz) = match &o.state {
        State::Ok { verdict, features, .. } => (match verdict {
            Verdict::Clean => Finding::Clean,
            Verdict::Narrowed => Finding::Narrowed,
            Verdict::Suspect => Finding::Suspect,
            Verdict::Upsampled => Finding::Upsampled,
        }, Some(features.cutoff_hz as f64)),
        State::KnownLossy => (Finding::KnownLossy, None),
        State::Inconclusive(_) => (Finding::Unknown, None),
        State::Partial(_) | State::Error(_) => (Finding::Error, None),
    };
    Inspection {
        finding, cutoff_hz,
        sample_rate: o.info.sample_rate.map(u64::from),
        detail: o.state.error().or_else(|| o.state.reason()).unwrap_or("").to_owned(),
    }
}
