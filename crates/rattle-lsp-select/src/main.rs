//! Windows entry point of the plugin: `bin/rattle-lsp.exe`.
//!
//! Claude Code starts `${CLAUDE_PLUGIN_ROOT}/bin/rattle-lsp` as a native
//! process, and Windows appends `.exe` to a name without an extension, so this
//! file is what runs there (the `sh` launcher next to it is for macOS, Linux
//! and Git Bash). It starts `rattle-lsp-windows-arm64.exe` on an ARM64 machine
//! and `rattle-lsp-windows-amd64.exe` otherwise, from the directory it lives
//! in, with the same arguments and standard streams, and exits with that
//! program's exit code. When the arm64 binary is missing it falls back to the
//! amd64 one, which Windows on ARM64 runs under emulation.
//!
//! This file is built for amd64, so on an ARM64 machine it runs under
//! emulation, where `PROCESSOR_ARCHITECTURE` says `AMD64`. The machine type is
//! read from environment variables only (no system calls, no `unsafe`):
//! `PROCESSOR_ARCHITEW6432` or `PROCESSOR_ARCHITECTURE` saying `ARM64`, or
//! `PROCESSOR_IDENTIFIER`, which Windows fills from the real CPU and which
//! starts with `ARMv8` on ARM64 even for an emulated process.

use std::env;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

fn is_arm(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim().to_ascii_uppercase().starts_with("ARM"))
}

/// True when the machine is ARM64, from the three environment values.
fn machine_is_arm64(emulated_host: Option<&str>, process: Option<&str>, cpu: Option<&str>) -> bool {
    is_arm(emulated_host) || is_arm(process) || is_arm(cpu)
}

/// The binaries to try, best first.
fn candidates(dir: &Path, arm64: bool) -> Vec<std::path::PathBuf> {
    let mut v = Vec::new();
    if arm64 {
        v.push(dir.join("rattle-lsp-windows-arm64.exe"));
    }
    v.push(dir.join("rattle-lsp-windows-amd64.exe"));
    v
}

fn main() -> ExitCode {
    let var = |n: &str| env::var(n).ok();
    let arm64 = machine_is_arm64(
        var("PROCESSOR_ARCHITEW6432").as_deref(),
        var("PROCESSOR_ARCHITECTURE").as_deref(),
        var("PROCESSOR_IDENTIFIER").as_deref(),
    );
    let exe = match env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("rattle-lsp: cannot find its own path: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some(dir) = exe.parent() else {
        eprintln!("rattle-lsp: cannot find the directory of {}", exe.display());
        return ExitCode::FAILURE;
    };
    let target = candidates(dir, arm64).into_iter().find(|p| p.is_file());
    let Some(target) = target else {
        eprintln!(
            "rattle-lsp: no rattle-lsp-windows-*.exe next to {}",
            exe.display()
        );
        return ExitCode::FAILURE;
    };
    let status = Command::new(&target)
        .args(env::args_os().skip(1))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();
    match status {
        Ok(s) => ExitCode::from(s.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1)),
        Err(e) => {
            eprintln!("rattle-lsp: cannot run {}: {e}", target.display());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARM_CPU: &str = "ARMv8 (64-bit) Family 8 Model 0 Revision   0, Apple";
    const X64_CPU: &str = "Intel64 Family 6 Model 151 Stepping 2, GenuineIntel";

    #[test]
    fn detects_the_machine() {
        assert!(machine_is_arm64(None, Some("ARM64"), None));
        assert!(machine_is_arm64(Some("ARM64"), Some("AMD64"), None));
        // An emulated amd64 process on an ARM64 machine.
        assert!(machine_is_arm64(None, Some("AMD64"), Some(ARM_CPU)));
        assert!(!machine_is_arm64(None, Some("AMD64"), Some(X64_CPU)));
        assert!(!machine_is_arm64(Some("AMD64"), Some("x86"), None));
        assert!(!machine_is_arm64(None, None, None));
    }

    #[test]
    fn arm64_falls_back_to_amd64() {
        let d = Path::new("d");
        assert_eq!(
            candidates(d, false),
            vec![d.join("rattle-lsp-windows-amd64.exe")]
        );
        assert_eq!(
            candidates(d, true),
            vec![
                d.join("rattle-lsp-windows-arm64.exe"),
                d.join("rattle-lsp-windows-amd64.exe")
            ]
        );
    }
}
