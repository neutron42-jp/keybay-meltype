use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use keybay_meltype_module::native::{MeltypeDirectHost, MeltypeNativeLib};

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Req {
    Info,
    Create,
    Handle { host_id: u64, event_json: String },
    Destroy { host_id: u64 },
    Shutdown,
}

#[derive(Debug, Serialize)]
struct Resp {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    raw: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    abi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data_dir: Option<String>,
}

impl Resp {
    fn ok() -> Self {
        Self {
            ok: true,
            error: None,
            host_id: None,
            raw: None,
            version: None,
            abi: None,
            runtime_dir: None,
            data_dir: None,
        }
    }

    fn err(msg: impl ToString) -> Self {
        Self {
            ok: false,
            error: Some(msg.to_string()),
            host_id: None,
            raw: None,
            version: None,
            abi: None,
            runtime_dir: None,
            data_dir: None,
        }
    }
}

fn redirect_stdout_keep_protocol() -> io::Result<File> {
    let proto_fd = unsafe { libc::dup(libc::STDOUT_FILENO) };
    if proto_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) } < 0 {
        let err = io::Error::last_os_error();
        unsafe { libc::close(proto_fd) };
        return Err(err);
    }
    Ok(unsafe { File::from_raw_fd(proto_fd) })
}

fn parse_runtime_dir_arg() -> Option<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--runtime-dir"
            && let Some(dir) = args.next()
        {
            return Some(PathBuf::from(dir));
        }
    }
    None
}

fn write_resp(out: &mut BufWriter<File>, resp: &Resp) -> Result<()> {
    let line = serde_json::to_string(resp)?;
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn main() -> Result<()> {
    // Isolate protocol stdout from any C/NativeAOT library output to fd 1.
    let proto_file = redirect_stdout_keep_protocol()?;
    let mut proto_out = BufWriter::new(proto_file);

    let runtime_dir = parse_runtime_dir_arg();
    let lib = match MeltypeNativeLib::load_from_default(runtime_dir.as_deref()) {
        Ok(lib) => Arc::new(lib),
        Err(e) => {
            let _ = write_resp(&mut proto_out, &Resp::err(e));
            return Ok(());
        }
    };

    let mut hosts: HashMap<u64, MeltypeDirectHost> = HashMap::new();
    let mut next_id: u64 = 1;
    let stdin = BufReader::new(io::stdin().lock());

    for line in stdin.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let req: Req = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                write_resp(&mut proto_out, &Resp::err(format!("bad request JSON: {e}")))?;
                continue;
            }
        };

        let mut should_exit = false;
        let resp = match req {
            Req::Info => Resp {
                version: lib.version(),
                abi: Some(lib.abi_name().to_string()),
                runtime_dir: Some(lib.runtime_dir().display().to_string()),
                data_dir: Some(lib.data_directory().display().to_string()),
                ..Resp::ok()
            },
            Req::Create => match lib.create_direct_host() {
                Ok(h) => {
                    let id = next_id;
                    next_id += 1;
                    hosts.insert(id, h);
                    Resp {
                        host_id: Some(id),
                        ..Resp::ok()
                    }
                }
                Err(e) => Resp::err(e),
            },
            Req::Handle {
                host_id,
                event_json,
            } => match hosts.get(&host_id) {
                Some(h) => match h.handle_json(&event_json) {
                    Ok(raw) => Resp {
                        raw: Some(raw),
                        ..Resp::ok()
                    },
                    Err(e) => Resp::err(e),
                },
                None => Resp::err(format!("unknown meltype host_id {host_id}")),
            },
            Req::Destroy { host_id } => {
                hosts.remove(&host_id);
                Resp::ok()
            }
            Req::Shutdown => {
                should_exit = true;
                Resp::ok()
            }
        };

        write_resp(&mut proto_out, &resp)?;
        if should_exit {
            break;
        }
    }

    hosts.clear();
    lib.shutdown();
    Ok(())
}
