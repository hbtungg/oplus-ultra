#[cfg(unix)]
use oplus_ultra_daemon::ipc::{
    event_hub::EventHub, runtime::RuntimeDir, uds_http::UdsHttpServer,
};
use oplus_ultra_daemon::{
    auto_connect, clipboard::ClipboardSync, discovery, probe, state::AppState,
};
use tokio::{net::TcpListener, task::JoinSet};
use tracing::info;
use tracing_subscriber::FmtSubscriber;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "--version" | "-V" => {
                println!("oplus-ultra-daemon {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--help" | "-h" => {
                print_usage();
                return Ok(());
            }
            "--ctl" => {
                #[cfg(unix)]
                {
                    return run_ctl(&args[1..]);
                }
                #[cfg(not(unix))]
                {
                    return Err("--ctl is only supported on Unix".into());
                }
            }
            _ => {}
        }
    }

    let subscriber = FmtSubscriber::builder()
        .with_max_level(oplus_ultra_daemon::log_level_from_env())
        .with_target(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber)?;

    let state = AppState::new();
    #[cfg(unix)]
    let directory = RuntimeDir::new()?;
    #[cfg(unix)]
    cleanup_transient_sockets(directory.path());
    #[cfg(unix)]
    let event_hub = EventHub::bind(state.clone(), &directory)?;
    #[cfg(unix)]
    let uds_server = UdsHttpServer::bind(state.clone(), &directory, "oplus-dsp-ipc")?;
    #[cfg(unix)]
    let rc_server = UdsHttpServer::bind(state.clone(), &directory, "dsprc-ipc")?;

    let mut control = Vec::new();
    let mut data = Vec::new();
    // OPLUS_NO_PROBE=1 leaves control/data ports to an external daemon.
    if std::env::var("OPLUS_NO_PROBE").as_deref() != Ok("1") {
        probe::initialize_ksc()?;
        for port in [10150u16, 10152, 10155] {
            control.push(TcpListener::bind(("0.0.0.0", port)).await?);
        }
        for port in [46888u16, 46999, 47888, 47999, 48999, 48888] {
            data.push(TcpListener::bind(("0.0.0.0", port)).await?);
        }
    }
    let announcer = discovery::Announcer::new(10150)?;
    let mut servers = JoinSet::<Result<(), Error>>::new();
    #[cfg(unix)]
    {
        servers.spawn(event_hub.run());
        servers.spawn(uds_server.run());
        servers.spawn(rc_server.run());
        info!("IPC runtime directory: {}", directory.path().display());
    }
    for listener in control {
        let state = state.clone();
        servers.spawn(async move {
            probe::serve_port_probe(listener, state).await;
            Ok(())
        });
    }
    for listener in data {
        let state = state.clone();
        servers.spawn(async move {
            probe::serve_data_listener_with_state(listener, state).await;
            Ok(())
        });
    }
    let peer_state = state.clone();
    let announcer = announcer.spawn_with_state(state.clone(), move || {
        peer_state
            .devices
            .try_read()
            .ok()
            .and_then(|devices| {
                devices
                    .values()
                    .filter_map(|device| device.ip_address.as_deref())
                    .find_map(|ip| ip.parse().ok())
            })
            .or_else(auto_connect::first_paired_lan_ip)
    });
    let usb_state = state.clone();
    servers.spawn(async move {
        oplus_ultra_daemon::usb_tunnel::run_usb_monitor(usb_state).await;
        Ok(())
    });
    let ble_state = state.clone();
    servers.spawn(async move {
        discovery::ble::run_ble_scanner(ble_state).await;
        Ok(())
    });
    let ac_state = state.clone();
    servers.spawn(async move {
        auto_connect::run_auto_connect(ac_state).await;
        Ok(())
    });
    let upd_state = state.clone();
    tokio::spawn(async move {
        oplus_ultra_daemon::updater::run_background_update_check(upd_state).await;
    });
    let tray_state = state.clone();
    tokio::spawn(async move {
        oplus_ultra_daemon::tray::run_tray(tray_state).await;
    });
    servers.spawn(async move {
        ClipboardSync::new(state).run().await;
        Ok(())
    });
    info!(
        "OPLUS ULTRA daemon v{} is ready and listening.",
        env!("CARGO_PKG_VERSION")
    );

    let result = tokio::select! {
        result = oplus_ultra_daemon::shutdown_signal() => result.map_err(Error::from),
        Some(result) = servers.join_next(), if !servers.is_empty() => {
            match result {
                Ok(Ok(())) => Err(std::io::Error::other("Server stopped unexpectedly").into()),
                Ok(Err(error)) => Err(error),
                Err(error) => Err(error.into()),
            }
        }
    };
    info!("Shutting down OPLUS ULTRA daemon...");
    servers.abort_all();
    while servers.join_next().await.is_some() {}
    let stopped = announcer.shutdown().await.map_err(Error::from);
    #[cfg(unix)]
    cleanup_transient_sockets(directory.path());
    info!("Cleanup complete.");
    result.and(stopped)
}

#[cfg(unix)]
fn cleanup_transient_sockets(runtime_dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(runtime_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("cast-video-") && name.ends_with(".sock") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn print_usage() {
    println!(
        "oplus-ultra-daemon {}\n\
         Usage:\n  \
           oplus-ultra-daemon                    Start the daemon\n  \
           oplus-ultra-daemon --version          Print version\n  \
           oplus-ultra-daemon --ctl <cmd> [args] Send IPC control command\n\n\
         Control commands:\n  \
           status                                Daemon status\n  \
           devices                               Connected devices\n  \
           discovered                            Discovered nearby devices\n  \
           discover                              Trigger active SDP discovery\n  \
           connect <ip> [device_id]              Connect to a device\n  \
           disconnect [device_id]                Disconnect active/specified device\n  \
           settings                              Show daemon settings & paired devices\n  \
           auto_connect [on|off]                 Get or toggle auto-connect on startup\n  \
           check_update                          Check GitHub Releases for updates\n  \
           apply_update                          Download, verify & apply latest update\n  \
           update_status                         Show current updater state",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(unix)]
fn run_ctl(args: &[String]) -> Result<(), Error> {
    let Some(cmd) = args.first().map(String::as_str) else {
        print_usage();
        return Err("missing --ctl subcommand".into());
    };

    let response = match cmd {
        "status" => uds_request("GET", "/status", None)?,
        "devices" => uds_request("GET", "/devices", None)?,
        "discovered" => uds_request("GET", "/discovered_devices", None)?,
        "discover" => uds_request("POST", "/discover", None)?,
        "settings" => uds_request("GET", "/settings", None)?,
        "auto_connect" => match args.get(1).map(String::as_str) {
            None => uds_request("GET", "/settings", None)?,
            Some("on" | "true" | "1") => {
                uds_request("POST", "/settings", Some(r#"{"auto_connect":true}"#))?
            }
            Some("off" | "false" | "0") => {
                uds_request("POST", "/settings", Some(r#"{"auto_connect":false}"#))?
            }
            Some(other) => {
                return Err(format!("invalid auto_connect value '{other}' (use on|off)").into());
            }
        },
        "connect" => {
            let ip = args
                .get(1)
                .ok_or("usage: --ctl connect <ip> [device_id]")?;
            let device_id = match args.get(2) {
                Some(id) => id.clone(),
                None => auto_connect::load_paired_devices()
                    .into_iter()
                    .find(|d| d.last_ip.as_deref() == Some(ip.as_str()))
                    .or_else(|| auto_connect::load_paired_devices().into_iter().next())
                    .map(|d| d.pdid)
                    .ok_or("device_id not provided and no paired device found")?,
            };
            let body = serde_json::json!({ "ip": ip, "device_id": device_id }).to_string();
            uds_request("POST", "/connect_device", Some(&body))?
        }
        "disconnect" => {
            let device_id = match args.get(1) {
                Some(id) => id.clone(),
                None => {
                    let raw = uds_request("GET", "/devices", None)?;
                    let val: serde_json::Value = serde_json::from_str(&raw)?;
                    val.get("data")
                        .and_then(|d| d.get("active_device_id"))
                        .and_then(|v| v.as_str())
                        .or_else(|| {
                            val.get("data")
                                .and_then(|d| d.get("devices"))
                                .and_then(|v| v.as_array())
                                .and_then(|arr| arr.first())
                                .and_then(|d| d.get("device_id"))
                                .and_then(|v| v.as_str())
                        })
                        .map(str::to_owned)
                        .ok_or("no active connected device to disconnect")?
                }
            };
            let body = serde_json::json!({ "device_id": device_id }).to_string();
            uds_request("POST", "/disconnect_device", Some(&body))?
        }
        "check_update" => uds_request("POST", "/update/check", None)?,
        "apply_update" => uds_request("POST", "/update/apply", None)?,
        "update_status" => uds_request("GET", "/update/status", None)?,
        other => return Err(format!("unknown --ctl subcommand: {other}").into()),
    };

    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&response) {
        println!("{}", serde_json::to_string_pretty(&val)?);
    } else {
        println!("{response}");
    }
    Ok(())
}

#[cfg(unix)]
fn uds_request(method: &str, path: &str, body: Option<&str>) -> Result<String, Error> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let runtime_dir = oplus_ultra_daemon::ipc::runtime::default_runtime_dir()
        .ok_or("IPC runtime directory not found (is oplus-ultra-daemon running?)")?;
    let sock_path = runtime_dir.join("oplus-dsp-ipc");
    let mut stream = UnixStream::connect(&sock_path).map_err(|err| {
        format!(
            "failed to connect to daemon IPC socket {}: {err}",
            sock_path.display()
        )
    })?;
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;

    let payload = body.unwrap_or("");
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let text = String::from_utf8(raw)?;
    if let Some(pos) = text.find("\r\n\r\n") {
        Ok(text[pos + 4..].to_string())
    } else {
        Ok(text)
    }
}
