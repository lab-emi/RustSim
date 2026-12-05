#![deny(unsafe_code)]

mod stimulus;
mod system;

use rustsim_engine::{Annotation, Report, ResourceLimits, RunOptions, Trace, compile};
use rustsim_ir::time::{FS_PER_PS, Tick, overflow};
use rustsim_ir::verilog::{Design, Reader};
use rustsim_ir::{Error, Library, Result, parse_liberty};
use rustsim_sdf::Corner;
use serde_json::{Number, json};
use std::collections::BTreeMap;
use std::fs::{File, read_to_string};
use std::io::{BufWriter, Write, stderr, stdout};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "\
Pure-Rust four-state Verilog and SDF gate-level simulation

Usage: rustsim run --top <module> [options] <verilog_files...>

  --lib <file.lib>        Bind Liberty cells (repeatable)
  --sdf <file.sdf>        Back-annotate SDF at the requested scope
  --sdf-corner <corner>   min, typ (default), or max
  --sdf-scope <path>      Top-relative or absolute hierarchy path
  --vcd <file.vcd>        Write a streaming VCD
  --stimulus <file.json>  Drive and verify timestamped vectors
  --define <name=value>   Define an object-like Verilog macro (repeatable)
  --include <directory>  Add a Verilog include directory (repeatable)
  --max-time-ps <n>       Last allowed simulation time in picoseconds
  --max-events <n>        Bound scheduled and processed simulation work
  --max-nodes <n>         Bound elaboration nodes and storage bits
  --max-vcd-bytes <n>     Bound the VCD output size
  --max-delta-cycles <n>  Bound zero-delay rounds at any timestamp
  --no-x-on-violation    Record timing violations without injecting X
  --json                 Emit a deterministic rusteda.v1 report on stdout
  --measure-wall         Include elapsed wall milliseconds in the report
";

fn main() -> ExitCode {
    let started = Instant::now();
    let mut args = std::env::args_os().skip(1);
    let Some(command) = args.next() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    if command == "--help" || command == "-h" {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if command == "--version" || command == "-V" {
        println!("rustsim {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let args = args.collect::<Vec<_>>();
    let json = args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--json");
    let measure = args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--measure-wall");
    if command == "run"
        && args
            .iter()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "--help" || arg == "-h")
    {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let report = if command == "run" {
        Config::parse(&args)
            .and_then(|config| simulate(&config))
            .unwrap_or_else(failure)
    } else {
        failure(Error::input(format!(
            "unknown command {}",
            command.to_string_lossy()
        )))
    };
    let code = if report.error.is_some() {
        2
    } else if report.passed() {
        0
    } else {
        1
    };
    let wall_ms = if measure {
        started.elapsed().as_millis()
    } else {
        0
    };
    if json {
        let json = summary(&report, wall_ms);
        let mut out = stdout().lock();
        if serde_json::to_writer(&mut out, &json).is_err() || writeln!(out).is_err() {
            return ExitCode::from(2);
        }
    } else {
        render_text(&report, wall_ms, measure);
    }
    ExitCode::from(code)
}

struct Config {
    top: String,
    sources: Vec<PathBuf>,
    libs: Vec<PathBuf>,
    sdf: Option<PathBuf>,
    scope: Option<Vec<String>>,
    corner: Corner,
    vcd: Option<PathBuf>,
    stimulus: Option<PathBuf>,
    includes: Vec<PathBuf>,
    definitions: BTreeMap<String, String>,
    limits: ResourceLimits,
    x_on_violation: bool,
    json: bool,
}

impl Config {
    fn parse(args: &[std::ffi::OsString]) -> Result<Self> {
        let mut config = Self {
            top: String::new(),
            sources: Vec::new(),
            libs: Vec::new(),
            sdf: None,
            scope: None,
            corner: Corner::Typ,
            vcd: None,
            stimulus: None,
            includes: Vec::new(),
            definitions: BTreeMap::new(),
            limits: ResourceLimits::default(),
            x_on_violation: true,
            json: false,
        };
        let mut args = args.iter();
        let mut filenames = false;
        while let Some(arg) = args.next() {
            if filenames {
                config.sources.push(arg.into());
                continue;
            }
            let flag = arg.to_str().unwrap_or("");
            match flag {
                "--" => filenames = true,
                "--json" => config.json = true,
                "--measure-wall" => {}
                "--no-x-on-violation" => config.x_on_violation = false,
                _ if flag.starts_with("--") => {
                    let (flag, inline) = flag
                        .split_once('=')
                        .map_or((flag, None), |(flag, value)| (flag, Some(value)));
                    let value = inline
                        .map(std::ffi::OsStr::new)
                        .or_else(|| args.next().map(|arg| arg.as_os_str()))
                        .ok_or_else(|| Error::input(format!("{flag} requires a value")))?;
                    let text = || {
                        value
                            .to_str()
                            .ok_or_else(|| Error::input(format!("{flag} requires UTF-8")))
                    };
                    match flag {
                        "--top" => config.top = text()?.to_owned(),
                        "--lib" => config.libs.push(value.into()),
                        "--sdf" => config.sdf = Some(value.into()),
                        "--sdf-corner" => config.corner = text()?.parse()?,
                        "--sdf-scope" => config.scope = Some(system::scope(text()?)),
                        "--vcd" => config.vcd = Some(value.into()),
                        "--stimulus" | "--vectors" => config.stimulus = Some(value.into()),
                        "--include" => config.includes.push(value.into()),
                        "--define" => {
                            let text = text()?;
                            let (name, value) = text.split_once('=').unwrap_or((text, "1"));
                            if name.is_empty()
                                || !name
                                    .bytes()
                                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                            {
                                return Err(Error::input(format!(
                                    "invalid Verilog macro name {name:?}"
                                )));
                            }
                            config.definitions.insert(name.to_owned(), value.to_owned());
                        }
                        "--max-time-ps" => {
                            config.limits.max_time = number::<Tick>(flag, text()?)?
                                .checked_mul(FS_PER_PS)
                                .ok_or_else(overflow)?
                        }
                        "--max-events" => config.limits.max_events = number(flag, text()?)?,
                        "--max-nodes" => config.limits.max_nodes = number(flag, text()?)?,
                        "--max-vcd-bytes" => config.limits.max_vcd_bytes = number(flag, text()?)?,
                        "--max-delta-cycles" => {
                            config.limits.max_delta_cycles = number(flag, text()?)?
                        }
                        _ => return Err(Error::input(format!("unknown option {flag}"))),
                    }
                }
                _ if flag.starts_with('-') => {
                    return Err(Error::input(format!("unknown option {flag}")));
                }
                _ => config.sources.push(arg.into()),
            }
        }
        if config.top.is_empty() || config.sources.is_empty() {
            return Err(Error::input(
                "rustsim run requires --top and at least one Verilog source",
            ));
        }
        if config.scope.is_some() && config.sdf.is_none() {
            return Err(Error::input("--sdf-scope requires --sdf"));
        }
        Ok(config)
    }
}

fn number<T: std::str::FromStr>(flag: &str, value: &str) -> Result<T> {
    value
        .parse()
        .map_err(|_| Error::input(format!("{flag} requires a nonnegative integer")))
}

fn simulate(config: &Config) -> Result<Report> {
    let mut design = Design::default();
    let mut reader = Reader {
        defines: config.definitions.clone(),
    };
    let mut top_directory = None;
    for file in &config.sources {
        reader
            .read_with(&read(file)?, &mut design, |name| {
                let from_source = file.parent().map(|parent| parent.join(name));
                let paths = from_source
                    .into_iter()
                    .chain(config.includes.iter().map(|path| path.join(name)));
                for path in paths {
                    if path.is_file() {
                        return read(&path);
                    }
                }
                read(Path::new(name))
            })
            .map_err(|error| error.at(file.display()))?;
        if top_directory.is_none() && design.modules.contains_key(&config.top) {
            top_directory = file.parent();
        }
    }
    let top = design.modules.get(&config.top).ok_or_else(|| {
        Error::new(
            "UNKNOWN_TOP",
            format!("top module {:?} is missing", config.top),
        )
    })?;
    let tasks = system::startup(top)?;
    let mut annotations = Vec::new();
    let mut sdf_inputs = Vec::new();
    for annotate in tasks.sdf {
        let file = related_path(&annotate.file, top_directory);
        annotations.push(annotation(
            &file,
            annotate.scope,
            annotate.corner.unwrap_or(config.corner),
        )?);
        sdf_inputs.push(file);
    }
    if let Some(file) = &config.sdf {
        annotations.push(annotation(
            file,
            config.scope.clone().unwrap_or_default(),
            config.corner,
        )?);
        sdf_inputs.push(file.clone());
    }
    let mut library = Library::new();
    for lib in &config.libs {
        library.extend(parse_liberty(&read(lib)?).map_err(|error| error.at(lib.display()))?);
    }
    let vectors = config
        .stimulus
        .as_ref()
        .map(|file| stimulus::parse(&read(file)?).map_err(|error| error.at(file.display())))
        .transpose()?
        .unwrap_or_default();
    let mut simulation = compile(
        &design,
        &library,
        &config.top,
        &annotations,
        config.corner,
        config.limits,
    )?;
    let trace_path = config.vcd.as_ref().or(tasks.dumpfile.as_ref());
    let mut file = if let Some(path) = trace_path {
        let inputs = config
            .sources
            .iter()
            .chain(&config.libs)
            .chain(sdf_inputs.iter())
            .chain(&config.stimulus);
        let existing = path.canonicalize().ok();
        if inputs.into_iter().any(|input| {
            path == input
                || existing
                    .as_ref()
                    .is_some_and(|resolved| input.canonicalize().ok().as_ref() == Some(resolved))
        }) {
            return Err(Error::input(format!(
                "VCD output overlaps input {}",
                path.display()
            )));
        }
        Some(File::create(path).map_err(|error| Error::from(error).at(path.display()))?)
    } else {
        None
    };
    let trace = file.as_mut().map(|file| Trace {
        writer: file,
        scopes: tasks.dump_scopes,
        depth: tasks.dump_depth,
    });
    let stdout = stdout().lock();
    let stderr = stderr().lock();
    let mut output: BufWriter<Box<dyn Write>> = if config.json {
        BufWriter::new(Box::new(stderr))
    } else {
        BufWriter::new(Box::new(stdout))
    };
    Ok(simulation.run(RunOptions {
        stimulus: &vectors,
        output: &mut output,
        trace,
        x_on_violation: config.x_on_violation,
    }))
}

fn read(file: &Path) -> Result<String> {
    read_to_string(file).map_err(|err| Error::from(err).at(file.display()))
}

fn related_path(file: &Path, source_directory: Option<&Path>) -> PathBuf {
    if !file.exists()
        && let Some(directory) = source_directory
    {
        return directory.join(file);
    }
    file.to_owned()
}

fn annotation(file: &Path, scope: Vec<String>, corner: Corner) -> Result<Annotation> {
    Ok(Annotation {
        scope,
        corner,
        sdf: rustsim_sdf::parse(&read(file)?).map_err(|error| error.at(file.display()))?,
    })
}

fn failure(error: Error) -> Report {
    Report {
        error: Some(error),
        ..Report::default()
    }
}

fn summary(report: &Report, wall_ms: u128) -> serde_json::Value {
    let ps = report.time_fs / FS_PER_PS;
    let fs = report.time_fs % FS_PER_PS;
    let sim_time_ps = if fs == 0 {
        Number::from(ps)
    } else {
        format!("{ps}.{fs:03}")
            .parse()
            .unwrap_or_else(|_| Number::from(ps))
    };
    json!({
        "schema": "rusteda.v1",
        "ok": report.passed(),
        "passed": report.passed(),
        "sim_time_ps": sim_time_ps,
        "sim_time_fs": report.time_fs,
        "events_processed": report.events_processed,
        "timing_violations": report.timing_violations,
        "assertions_failed": report.assertions.len(),
        "assertions": report.assertions,
        "vcd_bytes": report.vcd_bytes,
        "wall_ms": wall_ms,
        "error": report.error.as_ref().map(|error| json!({"code": error.code, "message": error.message})),
    })
}

fn render_text(report: &Report, wall_ms: u128, measure: bool) {
    for timing in &report.timing_violations {
        eprintln!(
            "{} {}.{} at {} fs ({} {} at {} fs, margin {} fs)",
            timing.kind,
            timing.instance,
            timing.pin,
            timing.time_fs,
            timing.edge,
            timing.clock,
            timing.clock_edge_fs,
            timing.margin_fs
        );
    }
    for assertion in &report.assertions {
        eprintln!(
            "{} at {} fs: {}",
            assertion.instance, assertion.time_fs, assertion.message
        );
    }
    if let Some(error) = &report.error {
        eprintln!("{error}");
    } else {
        let verdict = if report.passed() { "PASS" } else { "FAIL" };
        if measure {
            eprintln!(
                "{verdict} at {} fs, {} events, {wall_ms} ms wall",
                report.time_fs, report.events_processed
            );
        } else {
            eprintln!(
                "{verdict} at {} fs, {} events",
                report.time_fs, report.events_processed
            );
        }
    }
}
