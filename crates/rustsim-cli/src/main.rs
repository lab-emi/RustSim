#![deny(unsafe_code)]

mod stimulus;
mod system;

use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use rusteda_compute::BackendKind;
use rusteda_compute::device::{
    DeviceChoice, DeviceDecision, PrecisionClass, TaskKind, WorkloadProfile, select_device,
};
use rustsim_engine::{Annotation, Report, ResourceLimits, RunOptions, Trace, compile};
use rustsim_ir::time::{FS_PER_PS, Tick, overflow};
use rustsim_ir::verilog::{Design, Reader};
use rustsim_ir::{Error, Library, Result, parse_liberty};
use rustsim_sdf::Corner;
use serde_json::{Number, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{File, read_to_string};
use std::io::{BufWriter, Write, stderr, stdout};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

const ROOT_AFTER_HELP: &str = "\
Getting Started:
  # Simulate an RTL testbench with text summary:
  rustsim run --top tb design.v tb.v

  # Gate-level SDF back-annotated simulation with Liberty models and VCD trace:
  rustsim run --top tb --lib stdcells.lib --sdf routed.sdf --sdf-scope tb/dut \\
    --sdf-corner max --vcd waves.vcd --format json netlist.v tb.v

  # Drive and verify timestamped JSON stimulus vectors with automatic device/thread selection:
  rustsim run --top dut --stimulus vectors.json --device auto --threads 4 dut.v

Supported Verilog/SystemVerilog Subset:
  - Synthesizable Verilog-2001 and SV-2012 subset: module, primitive (UDP), assign,
    initial, always, always_ff, always_comb, always_latch, task, specify/SDF 3.0,
    Liberty cell functions/ff/latch, $display/$write/$strobe/$fatal/$error/$finish,
    $dumpfile/$dumpvars, and $sdf_annotate.
  - Not supported: SystemVerilog interface/modport declarations, classes, packages,
    or concurrent SVA assertions (flatten interface ports or elaborate with `rustsys`).

Simulation Limits:
  Bounded by default via --max-time-ps, --max-events (100M), --max-nodes (10M),
  --max-vcd-bytes (8 GiB), and --max-delta-cycles (10,000); violations exit with code 2.";

const RUN_AFTER_HELP: &str = "\
Examples:
  rustsim run --top tb rtl.v tb.v
  rustsim run --top tb --lib cells.lib --sdf chip.sdf --sdf-corner typ --vcd out.vcd netlist.v tb.v
  rustsim run --top dut --stimulus vectors.json --format json --device auto --threads 4 dut.v";

/// Output format for simulation reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum FormatArg {
    /// Human-readable summary on stderr (Verilog $display on stdout).
    #[default]
    Text,
    /// Deterministic rusteda.v1 JSON report on stdout (Verilog $display on stderr).
    Json,
}

/// Compute accelerator policy shared across RustEDA CLIs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
enum DeviceArg {
    /// Workload-aware CPU/GPU selection via rusteda-compute (default; falls back to CPU if no GPU).
    #[default]
    Auto,
    /// Pure-Rust CPU execution.
    Cpu,
    /// Request GPU acceleration (Apple Metal or NVIDIA CUDA; falls back to CPU for event-driven phases without a GPU kernel).
    Gpu,
    /// Apple Silicon Metal GPU backend.
    Metal,
    /// NVIDIA CUDA GPU backend.
    Cuda,
}

impl From<DeviceArg> for DeviceChoice {
    fn from(value: DeviceArg) -> Self {
        match value {
            DeviceArg::Cpu => Self::Cpu,
            DeviceArg::Gpu => Self::Gpu,
            DeviceArg::Auto => Self::Auto,
            DeviceArg::Metal => Self::Metal,
            DeviceArg::Cuda => Self::Cuda,
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "rustsim",
    version,
    propagate_version = true,
    about = "Pure-Rust four-state Verilog/SystemVerilog and IEEE 1497 SDF gate-level simulator",
    after_help = ROOT_AFTER_HELP
)]
struct Cli {
    /// Compute accelerator policy (`auto` default, `cpu`, `gpu`, `metal`, `cuda`; env: RUSTEDA_DEVICE).
    #[arg(
        long,
        global = true,
        value_enum,
        env = "RUSTEDA_DEVICE",
        default_value_t = DeviceArg::Auto,
        ignore_case = true
    )]
    device: DeviceArg,

    /// Worker thread budget for parallel combinational evaluation (0 = all logical cores).
    #[arg(long, global = true, default_value_t = 0, value_name = "N")]
    threads: usize,

    /// Report output format (text or json).
    #[arg(long, global = true, value_enum, default_value_t = FormatArg::Text)]
    format: FormatArg,

    /// Emit a deterministic rusteda.v1 JSON report on stdout (alias for --format json).
    #[arg(long, global = true)]
    json: bool,

    /// Suppress non-error status messages on stderr.
    #[arg(short = 'q', long, global = true, conflicts_with = "verbose")]
    quiet: bool,

    /// Print device scheduling, thread pool, and circuit statistics on stderr.
    #[arg(short = 'v', long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Elaborate and simulate Verilog/SystemVerilog sources.
    #[command(after_help = RUN_AFTER_HELP)]
    Run(RunArgs),
}

#[derive(Args, Debug)]
struct RunArgs {
    /// Top-level Verilog module name to elaborate and simulate.
    #[arg(long, value_name = "MODULE")]
    top: String,

    /// Bind Liberty cell library files (repeatable).
    #[arg(long = "lib", action = ArgAction::Append, value_name = "FILE.lib")]
    libs: Vec<PathBuf>,

    /// Back-annotate an IEEE 1497 SDF 3.0 delay/timing-check file.
    #[arg(long, value_name = "FILE.sdf")]
    sdf: Option<PathBuf>,

    /// SDF corner to extract: min, typ (default), or max.
    #[arg(long, default_value = "typ", value_name = "CORNER")]
    sdf_corner: Corner,

    /// Top-relative or absolute hierarchy path for --sdf back-annotation.
    #[arg(long, requires = "sdf", value_name = "PATH")]
    sdf_scope: Option<String>,

    /// Write a streaming VCD waveform file.
    #[arg(long, value_name = "FILE.vcd")]
    vcd: Option<PathBuf>,

    /// Drive and verify timestamped JSON stimulus vectors.
    #[arg(long, visible_alias = "vectors", value_name = "FILE.json")]
    stimulus: Option<PathBuf>,

    /// Define an object-like Verilog preprocessor macro NAME or NAME=VALUE (repeatable).
    #[arg(long = "define", action = ArgAction::Append, value_name = "NAME[=VALUE]")]
    defines: Vec<String>,

    /// Add a Verilog `include search directory (repeatable).
    #[arg(long = "include", action = ArgAction::Append, value_name = "DIR")]
    includes: Vec<PathBuf>,

    /// Last allowed simulation time in picoseconds.
    #[arg(long, value_name = "PS")]
    max_time_ps: Option<Tick>,

    /// Bound scheduled and processed simulation events.
    #[arg(long, value_name = "N")]
    max_events: Option<u64>,

    /// Bound elaboration nodes and storage bits.
    #[arg(long, value_name = "N")]
    max_nodes: Option<usize>,

    /// Bound the VCD output size in bytes.
    #[arg(long, value_name = "BYTES")]
    max_vcd_bytes: Option<u64>,

    /// Bound zero-delay delta rounds at any single timestamp.
    #[arg(long, value_name = "N")]
    max_delta_cycles: Option<u64>,

    /// Record SDF timing violations without injecting X onto flip-flop/latch outputs.
    #[arg(long)]
    no_x_on_violation: bool,

    /// Include elapsed wall-clock milliseconds in the report.
    #[arg(long)]
    measure_wall: bool,

    /// Verilog/SystemVerilog source files to elaborate.
    #[arg(required = true, value_name = "VERILOG_FILES")]
    sources: Vec<PathBuf>,
}

#[derive(Debug, Default)]
struct Prescan {
    json: bool,
    measure_wall: bool,
    quiet: bool,
    verbose: bool,
    device: DeviceChoice,
}

fn prescan(args: &[OsString]) -> Prescan {
    let mut out = Prescan {
        device: DeviceChoice::from_env_or_default(),
        ..Prescan::default()
    };
    let strs: Vec<String> = args
        .iter()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut i = 0;
    while i < strs.len() {
        let a = &strs[i];
        if a == "--" {
            break;
        }
        if a == "--json" {
            out.json = true;
        } else if a == "--measure-wall" {
            out.measure_wall = true;
        } else if a == "-q" || a == "--quiet" {
            out.quiet = true;
        } else if a == "-v" || a == "--verbose" {
            out.verbose = true;
        } else if let Some(v) = a.strip_prefix("--format=") {
            out.json = v.eq_ignore_ascii_case("json");
        } else if a == "--format"
            && let Some(v) = strs.get(i + 1)
        {
            out.json = v.eq_ignore_ascii_case("json");
            i += 1;
        } else if let Some(v) = a.strip_prefix("--device=") {
            if let Some(choice) = DeviceChoice::parse(v) {
                out.device = choice;
            }
        } else if a == "--device"
            && let Some(v) = strs.get(i + 1)
        {
            if let Some(choice) = DeviceChoice::parse(v) {
                out.device = choice;
            }
            i += 1;
        }
        i += 1;
    }
    out
}

fn main() -> ExitCode {
    let started = Instant::now();
    let raw_args: Vec<OsString> = std::env::args_os().collect();
    let pre = prescan(&raw_args);

    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(cli) => cli,
        Err(err) => {
            use clap::error::ErrorKind;
            match err.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    print!("{err}");
                    return ExitCode::SUCCESS;
                }
                _ => {
                    let wall_ms = if pre.measure_wall {
                        started.elapsed().as_millis()
                    } else {
                        0
                    };
                    if pre.json {
                        let rendered = err.render().to_string();
                        let first = rendered
                            .lines()
                            .next()
                            .unwrap_or("invalid command line")
                            .trim();
                        let message = first.strip_prefix("error: ").unwrap_or(first).to_owned();
                        let report = failure(Error::input(message));
                        return emit_report(
                            &report,
                            wall_ms,
                            true,
                            pre.measure_wall,
                            pre.quiet,
                            pre.verbose,
                            pre.device,
                            None,
                        );
                    }
                    let _ = err.print();
                    return ExitCode::from(2);
                }
            }
        }
    };

    let json_mode = cli.json || cli.format == FormatArg::Json;
    let device: DeviceChoice = cli.device.into();
    let threads = cli.threads;
    let quiet = cli.quiet;
    let verbose = cli.verbose;

    if threads > 0 {
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global();
    }

    let Command::Run(run_args) = cli.command;
    let measure = run_args.measure_wall;
    let (report, decision) =
        match Config::from_args(run_args, device, threads, json_mode, quiet, verbose)
            .and_then(|config| simulate(&config))
        {
            Ok((report, decision)) => (report, Some(decision)),
            Err(err) => (failure(err), None),
        };

    let wall_ms = if measure {
        started.elapsed().as_millis()
    } else {
        0
    };
    emit_report(
        &report,
        wall_ms,
        json_mode,
        measure,
        quiet,
        verbose,
        device,
        decision.as_ref(),
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_report(
    report: &Report,
    wall_ms: u128,
    json_mode: bool,
    measure: bool,
    quiet: bool,
    verbose: bool,
    requested_device: DeviceChoice,
    decision: Option<&DeviceDecision>,
) -> ExitCode {
    let code = if report.error.is_some() {
        2
    } else if report.passed() {
        0
    } else {
        1
    };
    if json_mode {
        let payload = summary(report, wall_ms, requested_device, decision);
        let mut out = stdout().lock();
        if serde_json::to_writer(&mut out, &payload).is_err() || writeln!(out).is_err() {
            return ExitCode::from(2);
        }
    } else {
        render_text(report, wall_ms, measure, quiet, verbose, decision);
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
    device: DeviceChoice,
    threads: usize,
    quiet: bool,
    verbose: bool,
}

impl Config {
    fn from_args(
        args: RunArgs,
        device: DeviceChoice,
        threads: usize,
        json: bool,
        quiet: bool,
        verbose: bool,
    ) -> Result<Self> {
        let mut definitions = BTreeMap::new();
        for raw in args.defines {
            let (name, value) = raw.split_once('=').unwrap_or((&raw, "1"));
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return Err(Error::input(format!("invalid Verilog macro name {name:?}")));
            }
            definitions.insert(name.to_owned(), value.to_owned());
        }
        let mut limits = ResourceLimits::default();
        if let Some(max_time_ps) = args.max_time_ps {
            limits.max_time = max_time_ps.checked_mul(FS_PER_PS).ok_or_else(overflow)?;
        }
        if let Some(max_events) = args.max_events {
            limits.max_events = max_events;
        }
        if let Some(max_nodes) = args.max_nodes {
            limits.max_nodes = max_nodes;
        }
        if let Some(max_vcd_bytes) = args.max_vcd_bytes {
            limits.max_vcd_bytes = max_vcd_bytes;
        }
        if let Some(max_delta_cycles) = args.max_delta_cycles {
            limits.max_delta_cycles = max_delta_cycles;
        }
        let scope = args.sdf_scope.as_deref().map(system::scope);
        if scope.is_some() && args.sdf.is_none() {
            return Err(Error::input("--sdf-scope requires --sdf"));
        }
        Ok(Self {
            top: args.top,
            sources: args.sources,
            libs: args.libs,
            sdf: args.sdf,
            scope,
            corner: args.sdf_corner,
            vcd: args.vcd,
            stimulus: args.stimulus,
            includes: args.includes,
            definitions,
            limits,
            x_on_violation: !args.no_x_on_violation,
            json,
            device,
            threads,
            quiet,
            verbose,
        })
    }
}

fn schedule_device(config: &Config, stats: rustsim_engine::CircuitStats) -> DeviceDecision {
    let workload = WorkloadProfile {
        task: TaskKind::SimLevelEval,
        elements: stats.combinational_gates.max(1) as u64,
        parallel_width: stats.max_level_width.max(1) as u64,
        sync_barriers: stats.max_level.saturating_add(1).max(1) as u64,
        ops_per_elem_barrier: 8.0,
        bytes_per_elem_barrier: 32.0,
        transfer_bytes: (stats.signals.max(1) as u64).saturating_mul(32),
        working_set_bytes: (stats.gates.max(1) as u64).saturating_mul(128),
        precision: PrecisionClass::Int32,
        gpu_kernel_available: false,
        cpu_threads: config.threads,
        gpu_warm: false,
    };
    match select_device(config.device, &workload) {
        Ok(decision) => decision,
        Err(_) => {
            // Single-instance event-driven 4-state RTL simulation runs on CPU. When a GPU
            // backend was explicitly requested, report the fallback cleanly rather than aborting.
            let cpu_baseline = select_device(DeviceChoice::Cpu, &workload).ok();
            let decision = DeviceDecision {
                requested: config.device,
                selected: BackendKind::Cpu,
                task: TaskKind::SimLevelEval,
                predicted_cpu_ms: cpu_baseline.as_ref().map_or(0.0, |d| d.predicted_cpu_ms),
                hardware: cpu_baseline.map_or_else(|| "cpu (unavailable)".into(), |d| d.hardware),
                predicted_gpu_ms: None,
                reason: format!(
                    "fallback_to_cpu: single-design event-driven RTL simulation has no {} kernel",
                    config.device.name()
                ),
            };
            if !config.quiet {
                eprintln!(
                    "note: --device {} requested, falling back to cpu (single-design event-driven \
                     4-state RTL simulation runs on CPU; use --threads N for parallel wide \
                     combinational levels)",
                    config.device.name()
                );
            }
            decision
        }
    }
}

fn simulate(config: &Config) -> Result<(Report, DeviceDecision)> {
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
    simulation.set_threads(config.threads);
    let stats = simulation.stats();
    let decision = schedule_device(config, stats);
    if config.verbose && !config.quiet {
        eprintln!(
            "note: {} (gates={}, comb={}, max_level_width={}, threads={})",
            decision.summary_line(),
            stats.gates,
            stats.combinational_gates,
            stats.max_level_width,
            if config.threads == 0 {
                rayon::current_num_threads()
            } else {
                config.threads
            }
        );
    }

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
    let report = simulation.run(RunOptions {
        stimulus: &vectors,
        output: &mut output,
        trace,
        x_on_violation: config.x_on_violation,
    });
    Ok((report, decision))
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

fn summary(
    report: &Report,
    wall_ms: u128,
    requested_device: DeviceChoice,
    decision: Option<&DeviceDecision>,
) -> serde_json::Value {
    let ps = report.time_fs / FS_PER_PS;
    let fs = report.time_fs % FS_PER_PS;
    let sim_time_ps = if fs == 0 {
        Number::from(ps)
    } else {
        format!("{ps}.{fs:03}")
            .parse()
            .unwrap_or_else(|_| Number::from(ps))
    };
    let selected_device = decision.map_or("cpu", |d| d.selected.name());
    let device_decision = decision.map(|d| {
        json!({
            "requested": d.requested.name(),
            "selected": d.selected.name(),
            "task": d.task.name(),
            "reason": d.reason,
            "hardware": d.hardware,
        })
    });
    json!({
        "schema": "rusteda.v1",
        "ok": report.passed(),
        "passed": report.passed(),
        "device": selected_device,
        "device_requested": requested_device.name(),
        "device_decision": device_decision,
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

fn render_text(
    report: &Report,
    wall_ms: u128,
    measure: bool,
    quiet: bool,
    verbose: bool,
    decision: Option<&DeviceDecision>,
) {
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
    } else if !quiet || !report.passed() {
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
        if verbose
            && !quiet
            && let Some(d) = decision
        {
            eprintln!(
                "device: {} (requested={}, reason={})",
                d.selected.name(),
                d.requested.name(),
                d.reason
            );
        }
    }
}
