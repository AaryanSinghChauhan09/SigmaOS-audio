// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
//! sigmaos-audio — SigmaOS audio control.
//!
//! A pactl/wpctl-style CLI over the PulseAudio-compatible socket
//! (PipeWire's pulse layer). Commands:
//!
//!   sigmaos-audio sinks|sources           List output/input devices
//!   sigmaos-audio volume <t> [get|set N|+N|-N]   Get/set volume percent
//!   sigmaos-audio mute <t> [toggle|get|on|off]
//!   sigmaos-audio default-sink|default-source <t|none>
//!   sigmaos-audio info                    Server summary
//!
//! `<t>` may be a pactl index, an exact sink/source name, or a unique
//! name/description substring.

use std::io::{self, Write};
use std::process::{Command, ExitCode, Stdio};

const USAGE: &str = "\
sigmaos-audio — SigmaOS audio control (PipeWire/PulseAudio backend)

USAGE:
    sigmaos-audio sinks                     List output devices
    sigmaos-audio sources                   List input devices
    sigmaos-audio volume <target> [arg]     Volume: get | set N | +N | -N (percent)
    sigmaos-audio mute <target> [mode]      Mute: toggle | on | off | get
    sigmaos-audio default-sink <target>     Set default output
    sigmaos-audio default-source <target>   Set default input
    sigmaos-audio info                      Server information
    sigmaos-audio --help | --version

<target> = pactl index, exact name, or unique name/description substring.
Requires a running PipeWire/PulseAudio server (pactl backend).";

// ============================ backend ============================

fn pactl_run(args: &[&str]) -> Result<String, String> {
    let out = Command::new("pactl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("failed to execute pactl: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "pactl {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

// ============================ parsing ============================

/// One row of `pactl list sinks|sources short`:
/// `<index>\t<name>\t<driver>\t<spec>\t<state>`
#[derive(Debug, Clone, PartialEq)]
struct Device {
    index: u32,
    name: String,
    driver: String,
    spec: String,
    state: String,
}

fn parse_short_listing(text: &str) -> Vec<Device> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 5 {
                return None;
            }
            Some(Device {
                index: f[0].trim().parse().ok()?,
                name: f[1].trim().to_string(),
                driver: f[2].trim().to_string(),
                spec: f[3].trim().to_string(),
                state: f[4].trim().to_string(),
            })
        })
        .collect()
}

/// Extract the first `NN%` token from `pactl get-*-volume` output.
fn parse_volume_percent(text: &str) -> Option<u32> {
    // Output looks like: "Volume: front-left: 65536 / 100% / 0.00 dB, ..."
    let pos = text.find('%')?;
    let mut start = pos;
    while start > 0 && text.as_bytes()[start - 1].is_ascii_digit() {
        start -= 1;
    }
    text[start..pos].parse().ok()
}

/// `pactl get-*-mute` → "Mute: yes|no"
fn parse_mute(text: &str) -> Option<bool> {
    let line = text.lines().find(|l| l.trim_start().starts_with("Mute:"))?;
    let val = line.split(':').nth(1)?.trim();
    match val {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// Normalize a user volume argument to pactl syntax.
/// Accepts "70", "70%", "+5", "-5", "5%".
fn normalize_volume(arg: &str) -> Result<String, String> {
    let t = arg.trim();
    if t.is_empty() {
        return Err("empty volume".into());
    }
    if let Some(rest) = t.strip_prefix('+') {
        let n: f64 = rest
            .trim_end_matches('%')
            .parse()
            .map_err(|_| format!("bad volume: {arg}"))?;
        if !(0.0..=150.0).contains(&n) {
            return Err(format!("volume out of range: {arg}"));
        }
        return Ok(format!("+{n}%"));
    }
    if let Some(rest) = t.strip_prefix('-') {
        let n: f64 = rest
            .trim_end_matches('%')
            .parse()
            .map_err(|_| format!("bad volume: {arg}"))?;
        if !(0.0..=150.0).contains(&n) {
            return Err(format!("volume out of range: {arg}"));
        }
        return Ok(format!("-{n}%"));
    }
    let n: f64 = t
        .trim_end_matches('%')
        .parse()
        .map_err(|_| format!("bad volume: {arg}"))?;
    if !(0.0..=150.0).contains(&n) {
        return Err(format!("volume out of range: {arg}"));
    }
    Ok(format!("{n}%"))
}

// ============================ resolution ============================

/// Resolve a user target (index | exact name | unique substring) to a
/// pactl-usable name or index string.
fn resolve_target(target: &str, devices: &[Device], kind: &str) -> Result<String, String> {
    if let Ok(idx) = target.parse::<u32>() {
        if devices.iter().any(|d| d.index == idx) {
            return Ok(idx.to_string());
        }
        return Err(format!("no {kind} with index {idx}"));
    }
    if devices.iter().any(|d| d.name == target) {
        return Ok(target.to_string());
    }
    // Unique substring match on name.
    let matches: Vec<&Device> = devices.iter().filter(|d| d.name.contains(target)).collect();
    match matches.len() {
        1 => Ok(matches[0].name.clone()),
        0 => Err(format!("no {kind} matching '{target}'")),
        n => Err(format!("'{target}' matches {n} {kind}s — be more specific")),
    }
}

// ============================ commands ============================

fn cmd_list(run: &dyn Fn(&[&str]) -> Result<String, String>, kind: &str) -> Result<(), String> {
    let list_kind = match kind {
        "sinks" => "sinks",
        "sources" => "sources",
        _ => unreachable!(),
    };
    let text = run(&["list", list_kind, "short"])?;
    let devices = parse_short_listing(&text);
    if devices.is_empty() {
        println!("no {list_kind} found");
        return Ok(());
    }
    println!("{:<4} {:<10} {:<22} NAME", "IDX", "STATE", "SPEC");
    for d in &devices {
        println!("{:<4} {:<10} {:<22} {}", d.index, d.state, d.spec, d.name);
    }
    Ok(())
}

fn cmd_volume(
    run: &dyn Fn(&[&str]) -> Result<String, String>,
    target: &str,
    arg: Option<&str>,
) -> Result<(), String> {
    let sinks = parse_short_listing(&run(&["list", "sinks", "short"])?);
    let sources = parse_short_listing(&run(&["list", "sources", "short"])?);
    // Try sinks first, then sources.
    let (resolved, is_sink) = match resolve_target(target, &sinks, "sink") {
        Ok(r) => (r, true),
        Err(_) => (resolve_target(target, &sources, "source")?, false),
    };
    let obj = if is_sink { "sink" } else { "source" };
    let base = [format!("get-{obj}-volume"), resolved.clone()];

    match arg {
        None | Some("get") => {
            let out = run(&[&base[0], &base[1]])?;
            match parse_volume_percent(&out) {
                Some(p) => println!("{resolved}: {p}%"),
                None => println!("{resolved}: {}", out.trim()),
            }
        }
        Some(a) => {
            let vol = normalize_volume(a)?;
            run(&[&format!("set-{obj}-volume"), &resolved, &vol])?;
            let out = run(&[&base[0], &base[1]])?;
            match parse_volume_percent(&out) {
                Some(p) => println!("{resolved}: {p}%"),
                None => println!("{resolved}: volume set to {vol}"),
            }
        }
    }
    Ok(())
}

fn cmd_mute(
    run: &dyn Fn(&[&str]) -> Result<String, String>,
    target: &str,
    mode: Option<&str>,
) -> Result<(), String> {
    let sinks = parse_short_listing(&run(&["list", "sinks", "short"])?);
    let sources = parse_short_listing(&run(&["list", "sources", "short"])?);
    let (resolved, is_sink) = match resolve_target(target, &sinks, "sink") {
        Ok(r) => (r, true),
        Err(_) => (resolve_target(target, &sources, "source")?, false),
    };
    let obj = if is_sink { "sink" } else { "source" };
    match mode.unwrap_or("toggle") {
        "get" => {
            let out = run(&[&format!("get-{obj}-mute"), &resolved])?;
            match parse_mute(&out) {
                Some(true) => println!("{resolved}: muted"),
                Some(false) => println!("{resolved}: unmuted"),
                None => println!("{resolved}: {}", out.trim()),
            }
        }
        m @ ("on" | "off" | "toggle") => {
            let val = match m {
                "on" => "1",
                "off" => "0",
                _ => "toggle",
            };
            run(&[&format!("set-{obj}-mute"), &resolved, val])?;
            let out = run(&[&format!("get-{obj}-mute"), &resolved])?;
            match parse_mute(&out) {
                Some(true) => println!("{resolved}: muted"),
                Some(false) => println!("{resolved}: unmuted"),
                None => println!("{resolved}: mute set to {m}"),
            }
        }
        other => return Err(format!("unknown mute mode '{other}' (toggle|on|off|get)")),
    }
    Ok(())
}

fn cmd_default(
    run: &dyn Fn(&[&str]) -> Result<String, String>,
    kind: &str,
    target: &str,
) -> Result<(), String> {
    let (list_kind, pactl_obj) = match kind {
        "default-sink" => ("sinks", "sink"),
        "default-source" => ("sources", "source"),
        _ => unreachable!(),
    };
    let devices = parse_short_listing(&run(&["list", list_kind, "short"])?);
    let resolved = if target == "none" || target == "@DEFAULT@" {
        target.to_string()
    } else {
        resolve_target(target, &devices, list_kind)?
    };
    run(&[&format!("set-default-{pactl_obj}"), &resolved])?;
    println!("default {pactl_obj} set to {resolved}");
    Ok(())
}

fn cmd_info(run: &dyn Fn(&[&str]) -> Result<String, String>) -> Result<(), String> {
    let out = run(&["info"])?;
    for line in out.lines() {
        let t = line.trim();
        if t.starts_with("Server Name:")
            || t.starts_with("Server Version:")
            || t.starts_with("Default Sink:")
            || t.starts_with("Default Source:")
            || t.starts_with("Sample Specification:")
        {
            println!("{t}");
        }
    }
    Ok(())
}

// ============================ main ============================

fn run_with(args: &[String]) -> Result<(), String> {
    let run: &dyn Fn(&[&str]) -> Result<String, String> = &pactl_run;
    match args.first().map(String::as_str) {
        Some("sinks") => cmd_list(run, "sinks"),
        Some("sources") => cmd_list(run, "sources"),
        Some("info") => cmd_info(run),
        Some("volume") => {
            let t = args.get(1).ok_or("volume requires a target")?;
            cmd_volume(run, t, args.get(2).map(String::as_str))
        }
        Some("mute") => {
            let t = args.get(1).ok_or("mute requires a target")?;
            cmd_mute(run, t, args.get(2).map(String::as_str))
        }
        Some("default-sink") => {
            let t = args.get(1).ok_or("default-sink requires a target")?;
            cmd_default(run, "default-sink", t)
        }
        Some("default-source") => {
            let t = args.get(1).ok_or("default-source requires a target")?;
            cmd_default(run, "default-source", t)
        }
        Some("--help") | Some("-h") | Some("help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some("--version") | Some("-V") => {
            println!("sigmaos-audio 0.2.0");
            Ok(())
        }
        Some(other) => Err(format!("unknown command '{other}'\n\n{USAGE}")),
        None => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run_with(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _ = writeln!(io::stderr(), "sigmaos-audio: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINKS_SHORT: &str = "\
51\talsa_output.hdmi.HiFi__sink\tPipeWire\ts32le 2ch 48000Hz\tSUSPENDED
54\talsa_output.pci.speaker__sink\tPipeWire\ts32le 2ch 48000Hz\tRUNNING
55\talsa_input.pci.mic__source\tPipeWire\ts32le 2ch 48000Hz\tIDLE
";

    #[test]
    fn parse_short_listing_extracts_fields() {
        let devs = parse_short_listing(SINKS_SHORT);
        assert_eq!(devs.len(), 3);
        assert_eq!(devs[0].index, 51);
        assert_eq!(devs[0].name, "alsa_output.hdmi.HiFi__sink");
        assert_eq!(devs[0].state, "SUSPENDED");
        assert_eq!(devs[1].state, "RUNNING");
    }

    #[test]
    fn parse_short_listing_skips_malformed() {
        let devs = parse_short_listing("garbage\n1\tname\tdriver\tspec\tstate\n");
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].index, 1);
    }

    #[test]
    fn parse_volume_percent_reads_pactl_output() {
        let out = "Volume: front-left: 65536 / 100% / 0.00 dB,   front-right: 65536 / 100% / 0.00 dB\n        balance 0.00";
        assert_eq!(parse_volume_percent(out), Some(100));
        let out2 = "Volume: front-left: 45875 / 70% / -9.00 dB";
        assert_eq!(parse_volume_percent(out2), Some(70));
        assert_eq!(parse_volume_percent("no volume here"), None);
    }

    #[test]
    fn parse_mute_reads_state() {
        assert_eq!(parse_mute("Mute: yes\n"), Some(true));
        assert_eq!(parse_mute("Mute: no\n"), Some(false));
        assert_eq!(parse_mute("other"), None);
    }

    #[test]
    fn normalize_volume_accepts_forms() {
        assert_eq!(normalize_volume("70").unwrap(), "70%");
        assert_eq!(normalize_volume("70%").unwrap(), "70%");
        assert_eq!(normalize_volume("+5").unwrap(), "+5%");
        assert_eq!(normalize_volume("-5%").unwrap(), "-5%");
        assert!(normalize_volume("abc").is_err());
        assert!(normalize_volume("200").is_err());
        assert!(normalize_volume("").is_err());
    }

    #[test]
    fn resolve_target_by_index_name_substring() {
        let devs = parse_short_listing(SINKS_SHORT);
        assert_eq!(resolve_target("51", &devs, "sink").unwrap(), "51");
        assert_eq!(
            resolve_target("alsa_output.pci.speaker__sink", &devs, "sink").unwrap(),
            "alsa_output.pci.speaker__sink"
        );
        assert_eq!(
            resolve_target("speaker", &devs, "sink").unwrap(),
            "alsa_output.pci.speaker__sink"
        );
        assert!(resolve_target("nonexistent", &devs, "sink").is_err());
    }

    #[test]
    fn cmd_list_prints_devices() {
        let calls: Vec<Vec<String>> = Vec::new();
        let _ = calls;
        // smoke: runner returning fixture
        let runner = |args: &[&str]| -> Result<String, String> {
            assert_eq!(args, &["list", "sinks", "short"]);
            Ok(SINKS_SHORT.to_string())
        };
        assert!(cmd_list(&runner, "sinks").is_ok());
    }

    #[test]
    fn cmd_volume_roundtrip() {
        // Simulated pactl state machine.
        let vol =
            std::cell::RefCell::new("Volume: front-left: 32768 / 50% / -20.00 dB".to_string());
        let set_args = std::cell::RefCell::new(Vec::<String>::new());
        let runner = |args: &[&str]| -> Result<String, String> {
            let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            match a[0].as_str() {
                "list" => Ok(SINKS_SHORT.to_string()),
                "get-sink-volume" => Ok(vol.borrow().clone()),
                "set-sink-volume" => {
                    *set_args.borrow_mut() = a.clone();
                    *vol.borrow_mut() = "Volume: front-left: 39321 / 60% / -15.00 dB".to_string();
                    Ok(String::new())
                }
                other => panic!("unexpected pactl call: {other}"),
            }
        };
        assert!(cmd_volume(&runner, "speaker", Some("+10")).is_ok());
        assert_eq!(
            set_args.borrow().as_slice(),
            ["set-sink-volume", "alsa_output.pci.speaker__sink", "+10%"]
        );
    }

    #[test]
    fn cmd_info_filters_server_fields() {
        let runner = |args: &[&str]| -> Result<String, String> {
            assert_eq!(args, &["info"]);
            Ok("Server Name: PulseAudio (on PipeWire 1.0.5)\nServer Version: 15.0.0\nDefault Sink: foo\nOther: x\n".to_string())
        };
        assert!(cmd_info(&runner).is_ok());
    }
}
