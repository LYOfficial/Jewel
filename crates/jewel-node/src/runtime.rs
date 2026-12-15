// SPDX-License-Identifier: GPL-3.0-or-later
//! A private copy per SSH channel, outside the repository and its import path.
use std::{fs, io};
use tempfile::TempDir;

const FILES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/agent.rs"));
const BOOT: &str = "import sys, runpy; sys.path.insert(0, sys.argv.pop(1)); runpy.run_module(sys.argv.pop(1), run_name='__main__')";
const CHECK: &str = "import sys; sys.path.insert(0, sys.argv.pop(1)); import jewel_agent.bench, jewel_agent.group; sys.exit(sys.version_info < (3, 11))";

pub(super) struct Runtime(TempDir);

impl Runtime {
    pub fn unpack() -> io::Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("jewel-runtime-")
            .tempdir()?;
        if !dir.path().is_absolute() || dir.path().to_str().is_none() {
            return Err(io::Error::other("invalid runtime directory"));
        }
        let package = dir.path().join("jewel_agent");
        fs::create_dir_all(package.join("harness/profiles"))?;
        for (name, bytes) in FILES {
            fs::write(package.join(name), bytes)?;
        }
        Ok(Self(dir))
    }

    // Ignore user site packages, PYTHONPATH and the working directory. Both
    // entry points need only the standard library and the pinned sources.
    fn python<'a>(&'a self, script: &'a str) -> [&'a str; 7] {
        [
            "python3",
            "-I",
            "-S",
            "-B",
            "-c",
            script,
            self.0.path().to_str().expect("validated runtime path"),
        ]
    }

    pub fn command(&self, bench: bool) -> Vec<String> {
        let args: &[&str] = if bench {
            &["jewel_agent.bench"]
        } else {
            &["jewel_agent.cli", "run", "--task-file", "-"]
        };
        self.python(BOOT)
            .into_iter()
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect()
    }

    pub async fn available() -> bool {
        let Ok(runtime) = Self::unpack() else {
            return false;
        };
        super::probe_command(&runtime.python(CHECK)).await
    }
}
