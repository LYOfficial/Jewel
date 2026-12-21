// SPDX-License-Identifier: GPL-3.0-or-later
//! SSH may be privileged. Nothing from a job is parsed until the whole node
//! process has changed identity. Deployment nodes never enter this mode.
use anyhow::{ensure, Context, Result};
use nix::{sys::prctl, unistd::*};
use std::{env, fs, os::unix::fs::MetadataExt, path::Path};

const MARKER: &str = "/etc/jewel-worker-v1";
const ACCOUNT: &str = "jewel-worker";
const HOME: &str = "/var/lib/jewel-worker";

fn identity() -> Result<(Uid, Gid)> {
    let meta = fs::symlink_metadata(MARKER)?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.uid() == 0
            && meta.gid() == 0
            && meta.mode() & 0o7777 == 0o644
            && meta.len() <= 22
    );
    let user = User::from_name(ACCOUNT)?.context("missing worker account")?;
    let group = Group::from_name(ACCOUNT)?.context("missing worker group")?;
    let (uid, gid) = (user.uid, user.gid);
    ensure!(
        (100..1000).contains(&uid.as_raw())
            && (100..1000).contains(&gid.as_raw())
            && group.gid == gid
            && group.mem.is_empty()
    );
    ensure!(user.dir == Path::new(HOME) && user.shell == Path::new("/usr/sbin/nologin"));
    ensure!(User::from_uid(uid)? == Some(user) && Group::from_gid(gid)? == Some(group));
    ensure!(fs::read_to_string(MARKER)? == format!("{uid}:{gid}\n"));
    let dir = fs::symlink_metadata(HOME)?;
    ensure!(
        dir.is_dir()
            && dir.uid() == uid.as_raw()
            && dir.gid() == gid.as_raw()
            && dir.mode() & 0o7777 == 0o700
    );
    Ok((uid, gid))
}

pub(super) fn enter() -> Result<bool> {
    ensure!(getuid().is_root() && geteuid().is_root());
    // An absent or damaged account must still permit diagnostics and repair.
    // No workload RPC is accepted in this state.
    let Ok((uid, gid)) = identity() else {
        return Ok(false);
    };
    prctl::set_no_new_privs()?;
    prctl::set_keepcaps(false)?;
    setgroups(&[])?;
    setresgid(gid, gid, gid)?;
    setresuid(uid, uid, uid)?;
    ensure!(
        getuid() == uid
            && geteuid() == uid
            && getgid() == gid
            && getegid() == gid
            && getgroups()?.is_empty()
    );
    for (key, _) in env::vars_os() {
        env::remove_var(key);
    }
    env::set_var("HOME", HOME);
    env::set_var("USER", ACCOUNT);
    env::set_var("LOGNAME", ACCOUNT);
    env::set_var("PATH", "/usr/bin:/bin");
    env::set_var("LANG", "C.UTF-8");
    env::set_current_dir(HOME)?;
    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
    fs::create_dir_all(".jewel")?;
    let state = fs::symlink_metadata(".jewel")?;
    ensure!(state.is_dir() && state.uid() == uid.as_raw() && state.mode() & 0o077 == 0);
    Ok(true)
}
