//! Optional pen/tablet helper with honest capability reporting.
//!
//! The helper is an external executable named by `MOCRAFT_PEN_HELPER` speaking
//! newline-delimited JSON over stdin/stdout. Capabilities come from observed
//! data, never from a platform name or an unverified declaration.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

const ENV_HELPER: &str = "MOCRAFT_PEN_HELPER";
const PROTOCOL_VERSION: u32 = 1;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(750);
const OBSERVATION_TIMEOUT: Duration = Duration::from_millis(200);
const MAX_OBSERVED_LINES: usize = 16;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InputBackend {
    Generic,
    Helper,
}

/// Serializable capability report read by the UI on startup.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputCapabilities {
    pub backend: InputBackend,
    pub pressure: bool,
    pub tilt: bool,
    pub coalesced: bool,
    pub dropped_packets: u64,
    pub coalesced_packets: u64,
    pub notes: Vec<String>,
}

impl InputCapabilities {
    pub fn generic() -> Self {
        Self {
            backend: InputBackend::Generic,
            pressure: false,
            tilt: false,
            coalesced: false,
            dropped_packets: 0,
            coalesced_packets: 0,
            notes: Vec::new(),
        }
    }

    fn unavailable(reason: &str) -> Self {
        Self {
            notes: vec![format!("helper unavailable: {reason}")],
            ..Self::generic()
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
struct DeclaredCapabilities {
    #[serde(default)]
    pressure: bool,
    #[serde(default)]
    tilt: bool,
    #[serde(default)]
    coalesced: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum HelperLine {
    Hello {
        protocol: u32,
        capabilities: DeclaredCapabilities,
    },
    Sample {
        pressure: Option<f32>,
        #[serde(rename = "tiltX")]
        tilt_x: Option<f32>,
        #[serde(rename = "tiltY")]
        tilt_y: Option<f32>,
        #[serde(default)]
        coalesced: u64,
    },
    Dropped {
        #[serde(default = "one_packet")]
        count: u64,
    },
    Coalesced {
        #[serde(default = "one_packet")]
        count: u64,
    },
}

fn one_packet() -> u64 {
    1
}

fn parse_line(line: &str) -> Result<HelperLine, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err("empty helper line".to_owned());
    }
    serde_json::from_str(trimmed).map_err(|error| format!("invalid helper line: {error}"))
}

/// Tracks declared claims against what the helper actually sends.
struct Observer {
    report: InputCapabilities,
    declared: DeclaredCapabilities,
    samples: u64,
}

impl Observer {
    fn generic() -> Self {
        Self {
            report: InputCapabilities::generic(),
            declared: DeclaredCapabilities::default(),
            samples: 0,
        }
    }

    fn hello(&mut self, declared: DeclaredCapabilities) {
        self.declared = declared;
        self.report.backend = InputBackend::Helper;
        self.refresh_notes();
    }

    fn observe(&mut self, line: &HelperLine) {
        match line {
            HelperLine::Hello { .. } => {}
            HelperLine::Sample {
                pressure,
                tilt_x,
                tilt_y,
                coalesced,
                ..
            } => {
                self.samples += 1;
                if self.declared.pressure
                    && pressure
                        .is_some_and(|value| value.is_finite() && (0.0..=1.0).contains(&value))
                {
                    self.report.pressure = true;
                }
                let has_tilt = [tilt_x, tilt_y]
                    .into_iter()
                    .flatten()
                    .any(|value| value.is_finite() && *value != 0.0);
                if self.declared.tilt && has_tilt {
                    self.report.tilt = true;
                }
                if self.declared.coalesced && *coalesced > 0 {
                    self.report.coalesced = true;
                    self.report.coalesced_packets =
                        self.report.coalesced_packets.saturating_add(*coalesced);
                }
            }
            HelperLine::Dropped { count } => {
                self.report.dropped_packets = self.report.dropped_packets.saturating_add(*count);
            }
            HelperLine::Coalesced { count } => {
                self.report.coalesced_packets =
                    self.report.coalesced_packets.saturating_add(*count);
                if self.declared.coalesced && *count > 0 {
                    self.report.coalesced = true;
                }
            }
        }
        self.refresh_notes();
    }

    fn refresh_notes(&mut self) {
        let mut notes = Vec::new();
        if self.report.backend == InputBackend::Helper {
            if self.samples == 0 {
                notes.push("no helper samples observed".to_owned());
            }
            if self.declared.pressure && !self.report.pressure {
                notes.push("pressure declared but no pressure values observed".to_owned());
            }
            if self.declared.tilt && !self.report.tilt {
                notes.push("tilt declared but no non-zero tilt values observed".to_owned());
            }
            if self.declared.coalesced && !self.report.coalesced {
                notes.push("coalesced packets declared but none observed".to_owned());
            }
        }
        if self.report.dropped_packets > 0 {
            notes.push(format!(
                "helper dropped {} packets",
                self.report.dropped_packets
            ));
        }
        self.report.notes = notes;
    }
}

/// Managed helper process; killing it on drop ends the reader thread too.
pub struct InputState {
    shared: Arc<Mutex<Observer>>,
    child: Mutex<Option<Child>>,
}

impl InputState {
    pub fn from_env() -> Self {
        Self::probe(std::env::var(ENV_HELPER).ok().as_deref())
    }

    pub fn capabilities(&self) -> InputCapabilities {
        self.shared.lock().map_or_else(
            |_| InputCapabilities::generic(),
            |observer| observer.report.clone(),
        )
    }

    fn from_report(report: InputCapabilities) -> Self {
        Self {
            shared: Arc::new(Mutex::new(Observer {
                report,
                declared: DeclaredCapabilities::default(),
                samples: 0,
            })),
            child: Mutex::new(None),
        }
    }

    /// Bounded handshake and observation; a missing, silent, or broken helper
    /// never panics or blocks painting.
    pub fn probe(helper_path: Option<&str>) -> Self {
        let Some(path) = helper_path.filter(|path| !path.is_empty()) else {
            return Self::from_report(InputCapabilities::generic());
        };
        let mut child = match Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                return Self::from_report(InputCapabilities::unavailable(&error.to_string()));
            }
        };
        let Some(stdout) = child.stdout.take() else {
            kill_child(child);
            return Self::from_report(InputCapabilities::unavailable("no stdout pipe"));
        };
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        let mut observer = Observer::generic();
        let handshake = match rx.recv_timeout(HANDSHAKE_TIMEOUT) {
            Ok(Ok(line)) => match parse_line(&line) {
                Ok(HelperLine::Hello {
                    protocol,
                    capabilities,
                }) if protocol == PROTOCOL_VERSION => {
                    observer.hello(capabilities);
                    Ok(())
                }
                Ok(_) => Err("expected protocol 1 hello".to_owned()),
                Err(error) => Err(error),
            },
            Ok(Err(error)) => Err(format!("helper output error: {error}")),
            Err(mpsc::RecvTimeoutError::Timeout) => Err("handshake timed out".to_owned()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("helper exited before hello".to_owned())
            }
        };
        if let Err(reason) = handshake {
            kill_child(child);
            return Self::from_report(InputCapabilities::unavailable(&reason));
        }

        for _ in 0..MAX_OBSERVED_LINES {
            match rx.recv_timeout(OBSERVATION_TIMEOUT) {
                Ok(Ok(line)) => {
                    if let Ok(parsed) = parse_line(&line) {
                        observer.observe(&parsed);
                    }
                }
                _ => break,
            }
        }

        let shared = Arc::new(Mutex::new(observer));
        let background = Arc::clone(&shared);
        thread::spawn(move || {
            for line in rx {
                if let Ok(text) = line
                    && let Ok(parsed) = parse_line(&text)
                    && let Ok(mut observer) = background.lock()
                {
                    observer.observe(&parsed);
                }
            }
        });
        Self {
            shared,
            child: Mutex::new(Some(child)),
        }
    }
}

impl Drop for InputState {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.child.lock()
            && let Some(child) = guard.take()
        {
            kill_child(child);
        }
    }
}

fn kill_child(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU32 = AtomicU32::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir().join(format!(
                "mocraft-input-{tag}-{}-{}-{}",
                std::process::id(),
                stamp,
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn script_fixture(temp: &TempDir, name: &str, body: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = temp.0.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write script");
        let mut permissions = fs::metadata(&path).expect("metadata").permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&path, permissions).expect("chmod");
        path.to_string_lossy().into_owned()
    }

    fn feed(lines: &[&str]) -> Observer {
        let mut observer = Observer::generic();
        let hello = parse_line(lines[0]).expect("hello");
        let HelperLine::Hello { capabilities, .. } = hello else {
            panic!("first line must be hello");
        };
        observer.hello(capabilities);
        for line in &lines[1..] {
            observer.observe(&parse_line(line).expect("parse"));
        }
        observer
    }

    #[test]
    fn generic_defaults_report_no_capabilities() {
        let caps = InputState::probe(None).capabilities();
        assert_eq!(caps.backend, InputBackend::Generic);
        assert!(!caps.pressure);
        assert!(!caps.tilt);
        assert!(!caps.coalesced);
        assert_eq!(caps.dropped_packets, 0);
        assert!(caps.notes.is_empty());
    }

    #[test]
    fn parses_hello_samples_and_packet_counts() {
        let hello = parse_line(
            r#"{"type":"hello","protocol":1,"capabilities":{"pressure":true,"tilt":false}}"#,
        )
        .expect("hello");
        assert!(matches!(
            hello,
            HelperLine::Hello {
                protocol: 1,
                capabilities: DeclaredCapabilities {
                    pressure: true,
                    tilt: false,
                    ..
                }
            }
        ));
        let sample =
            parse_line(r#"{"type":"sample","x":12.5,"y":4,"pressure":0.75,"tiltX":10,"tiltY":-2}"#)
                .expect("sample");
        assert!(matches!(
            sample,
            HelperLine::Sample {
                pressure: Some(0.75),
                tilt_x: Some(10.0),
                tilt_y: Some(-2.0),
                ..
            }
        ));
        assert!(matches!(
            parse_line(r#"{"type":"dropped"}"#),
            Ok(HelperLine::Dropped { count: 1 })
        ));
        assert!(matches!(
            parse_line(r#"{"type":"dropped","count":3}"#),
            Ok(HelperLine::Dropped { count: 3 })
        ));
        assert!(matches!(
            parse_line(r#"{"type":"coalesced","count":2}"#),
            Ok(HelperLine::Coalesced { count: 2 })
        ));
    }

    #[test]
    fn rejects_malformed_and_unknown_lines() {
        for line in [
            "",
            "not json",
            r#"{"type":"unknown"}"#,
            r#"{"type":"sample","pressure":"bad"}"#,
        ] {
            assert!(parse_line(line).is_err(), "should reject {line}");
        }
    }

    #[test]
    fn tilt_claim_without_nonzero_tilt_data_stays_false() {
        let observer = feed(&[
            r#"{"type":"hello","protocol":1,"capabilities":{"pressure":true,"tilt":true}}"#,
            r#"{"type":"sample","x":1,"y":2,"pressure":0.4}"#,
            r#"{"type":"sample","x":2,"y":3,"pressure":0.8,"tiltX":0,"tiltY":0}"#,
        ]);
        assert_eq!(observer.report.backend, InputBackend::Helper);
        assert!(observer.report.pressure);
        assert!(!observer.report.tilt);
        assert!(
            observer
                .report
                .notes
                .iter()
                .any(|note| note.contains("tilt"))
        );
    }

    #[test]
    fn dropped_and_coalesced_packets_are_counted() {
        let observer = feed(&[
            r#"{"type":"hello","protocol":1,"capabilities":{"pressure":true,"coalesced":true}}"#,
            r#"{"type":"sample","x":1,"y":1,"pressure":0.5,"coalesced":2}"#,
            r#"{"type":"dropped","count":3}"#,
            r#"{"type":"coalesced","count":4}"#,
        ]);
        assert!(observer.report.coalesced);
        assert_eq!(observer.report.coalesced_packets, 6);
        assert_eq!(observer.report.dropped_packets, 3);
        assert!(
            observer
                .report
                .notes
                .iter()
                .any(|note| note.contains("3 packets"))
        );
    }

    #[test]
    fn missing_helper_never_panics_and_reports_generic() {
        for path in [None, Some(""), Some("/nonexistent/mocraft-pen-helper")] {
            let caps = InputState::probe(path).capabilities();
            assert_eq!(caps.backend, InputBackend::Generic);
            assert!(!caps.pressure && !caps.tilt && !caps.coalesced);
        }
        let bad = InputState::probe(Some("/nonexistent/mocraft-pen-helper")).capabilities();
        assert!(
            bad.notes
                .iter()
                .any(|note| note.contains("helper unavailable"))
        );
    }

    #[test]
    fn non_executable_helper_falls_back_to_generic() {
        let temp = TempDir::new("not-exec");
        let path = temp.0.join("helper.sh");
        fs::write(&path, "#!/bin/sh\necho hi\n").expect("write");
        let caps = InputState::probe(Some(&path.to_string_lossy())).capabilities();
        assert_eq!(caps.backend, InputBackend::Generic);
        assert!(
            caps.notes
                .iter()
                .any(|note| note.contains("helper unavailable"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn silent_helper_handshake_times_out_with_reason() {
        let temp = TempDir::new("silent");
        let path = script_fixture(&temp, "silent.sh", "sleep 5");
        let caps = InputState::probe(Some(&path)).capabilities();
        assert_eq!(caps.backend, InputBackend::Generic);
        assert!(caps.notes.iter().any(
            |note| note.contains("helper unavailable") && note.contains("handshake timed out")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn crashing_helper_reports_unavailable_with_reason() {
        let temp = TempDir::new("crash");
        let path = script_fixture(&temp, "crash.sh", "printf 'oops\\n'\nexit 1");
        let caps = InputState::probe(Some(&path)).capabilities();
        assert_eq!(caps.backend, InputBackend::Generic);
        assert!(caps.notes.iter().any(
            |note| note.contains("helper unavailable") && note.contains("invalid helper line")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn synthetic_device_fixture_reports_partial_capabilities_honestly() {
        let temp = TempDir::new("fixture");
        let path = script_fixture(
            &temp,
            "device.sh",
            concat!(
                "printf '%s\\n' '{\"type\":\"hello\",\"protocol\":1,\"capabilities\":{\"pressure\":true,\"tilt\":true,\"coalesced\":true}}'\n",
                "printf '%s\\n' '{\"type\":\"sample\",\"x\":10,\"y\":20,\"pressure\":0.6,\"tiltX\":0,\"tiltY\":0}'\n",
                "printf '%s\\n' '{\"type\":\"dropped\",\"count\":2}'\n",
                "sleep 2"
            ),
        );
        let caps = InputState::probe(Some(&path)).capabilities();
        assert_eq!(caps.backend, InputBackend::Helper);
        assert!(caps.pressure, "observed pressure is promoted");
        assert!(!caps.tilt, "zero tilt is not promoted to tilt support");
        assert!(
            !caps.coalesced,
            "declared coalesced without data is not promoted"
        );
        assert_eq!(caps.dropped_packets, 2);
        assert!(caps.notes.iter().any(|note| note.contains("tilt")));
        assert!(caps.notes.iter().any(|note| note.contains("2 packets")));
    }
}
