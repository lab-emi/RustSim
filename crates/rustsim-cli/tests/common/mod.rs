#![allow(dead_code)]

use serde_json::Value;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let rustsim = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dir = rustsim.join("target").join("integration").join(format!(
            "{name}-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn write(&self, name: &str, data: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, data).unwrap();
        path
    }

    pub fn command(&self, executable: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(executable);
        command.current_dir(&self.0).env("TMPDIR", &self.0);
        command
    }

    pub fn rustsim(&self) -> Command {
        self.command(env!("CARGO_BIN_EXE_rustsim"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn success(command: &mut Command) -> Output {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("{command:?}: {error}"));
    assert!(
        output.status.success(),
        "{command:?}: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

pub fn report(output: &Output, code: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let payload: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(payload["schema"], "rusteda.v1");
    assert_eq!(payload["passed"], code == 0);
    assert_eq!(payload["ok"], code == 0);
    payload
}

pub fn binary(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).map_or_else(
        || {
            let default_path = Path::new(default);
            if default_path.is_file() {
                default_path.to_owned()
            } else {
                default_path
                    .file_name()
                    .map_or_else(|| PathBuf::from(default), PathBuf::from)
            }
        },
        PathBuf::from,
    )
}

pub fn workspace_binary(var: &str, module: &str, program: &str) -> PathBuf {
    if let Some(path) = std::env::var_os(var) {
        return PathBuf::from(path);
    }
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../..")
        .join(".work/target")
        .join(module)
        .join("release")
        .join(program);
    path.canonicalize()
        .unwrap_or_else(|err| panic!("{var}: {}: {err}", path.display()))
}

pub struct Pdk {
    pub label: &'static str,
    pub library: PathBuf,
    pub models: PathBuf,
    pub udp: PathBuf,
    pub flop: &'static str,
    pub reset: &'static str,
    pub buffer: &'static str,
    pub buffer_input: &'static str,
    pub buffer_output: &'static str,
}

const IHP: &str =
    "ihp-open-pdk/0fb193056ce47b8dcc2d6634037123ff14fc49e5e65948bd024a630380e08842/root/ihp-sg13g2";
const SKY130: &str = "sky130/3f30905e77ada11356a5098441448049bb2084ef83d9dcb23642006b5acd1ec2/root/ciel/sky130/versions/e7a6777d157a9d94c7ac757457b9e4309e9e9000/sky130A";
const GF180: &str = "gf180mcu/ed7228f6a47790ce8d9f717d59513a0ae86a2c4e5d35bf605875e4b799dc0c09/root/share/pdk/gf180mcuD";

pub fn pdks() -> [Pdk; 3] {
    let root = std::env::var_os("RUSTSIM_PDK_ROOT")
        .map_or_else(|| PathBuf::from("/Users/cgao/pdks"), PathBuf::from);
    let ihp = root.join(IHP).join("libs.ref/sg13g2_stdcell");
    let sky = root.join(SKY130).join("libs.ref/sky130_fd_sc_hd");
    let gf = root.join(GF180).join("libs.ref/gf180mcu_fd_sc_mcu7t5v0");
    [
        Pdk {
            label: "IHP SG13G2",
            library: ihp.join("lib/sg13g2_stdcell_typ_1p20V_25C.lib"),
            models: ihp.join("verilog/sg13g2_stdcell.v"),
            udp: ihp.join("verilog/sg13g2_udp.v"),
            flop: "sg13g2_dfrbpq_1",
            reset: "RESET_B",
            buffer: "sg13g2_buf_1",
            buffer_input: "A",
            buffer_output: "X",
        },
        Pdk {
            label: "SKY130A",
            library: sky.join("lib/sky130_fd_sc_hd__tt_025C_1v80.lib"),
            models: sky.join("verilog/sky130_fd_sc_hd.v"),
            udp: sky.join("verilog/primitives.v"),
            flop: "sky130_fd_sc_hd__dfrtp_1",
            reset: "RESET_B",
            buffer: "sky130_fd_sc_hd__buf_1",
            buffer_input: "A",
            buffer_output: "X",
        },
        Pdk {
            label: "GF180MCU D",
            library: gf.join("lib/gf180mcu_fd_sc_mcu7t5v0__tt_025C_5v00.lib"),
            models: gf.join("verilog/gf180mcu_fd_sc_mcu7t5v0.v"),
            udp: gf.join("verilog/primitives.v"),
            flop: "gf180mcu_fd_sc_mcu7t5v0__dffrnq_1",
            reset: "RN",
            buffer: "gf180mcu_fd_sc_mcu7t5v0__buf_1",
            buffer_input: "I",
            buffer_output: "Z",
        },
    ]
}
