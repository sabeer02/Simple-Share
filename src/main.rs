mod config;
mod handlers;

use axum::{
    routing::{delete, get, post, put},
    Router,
};
use config::{default_config_path, load_or_init_config};
use handlers::{
    abort_upload, add_location, check_existing, delete_location, download_file, download_zip,
    get_info, list_files, list_locations, serve_index, upload_chunk, AppState,
};
use qrcode::{render::unicode, QrCode};
use std::io::Read;
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;

struct CliArgs {
    port: u16,
    no_auth: bool,
    config_path: PathBuf,
}

fn parse_args() -> CliArgs {
    let mut port: u16 = 8080;
    let mut no_auth = false;
    let mut config_path = default_config_path();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-p" | "--port" => {
                if let Some(val) = args.next() {
                    if let Ok(p) = val.parse::<u16>() {
                        port = p;
                    }
                }
            }
            "--no-auth" => no_auth = true,
            "-c" | "--config" => {
                if let Some(val) = args.next() {
                    config_path = PathBuf::from(val);
                }
            }
            "-h" | "--help" => {
                println!("Simple Share — Local LAN file & media transfer");
                println!();
                println!("Usage: simple-share [OPTIONS]");
                println!("  -p, --port <PORT>     Port to listen on (default: 8080)");
                println!("  --no-auth             Disable session PIN/token protection");
                println!("  -c, --config <PATH>   Path to locations.json config");
                println!("  -h, --help            Show this help message");
                std::process::exit(0);
            }
            _ => {}
        }
    }

    CliArgs {
        port,
        no_auth,
        config_path,
    }
}

fn detect_lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

fn generate_token() -> String {
    let mut buf = [0u8; 3];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    } else {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(123456);
        buf = [(nanos & 0xff) as u8, ((nanos >> 8) & 0xff) as u8, ((nanos >> 16) & 0xff) as u8];
    }
    format!("{:02X}{:02X}{:02X}", buf[0], buf[1], buf[2])
}

fn print_banner(lan_ip: &str, port: u16, token: Option<&str>, config_path: &PathBuf) {
    let base_url = format!("http://{lan_ip}:{port}");
    let qr_url = match token {
        Some(t) => format!("{base_url}/?token={t}"),
        None => base_url.clone(),
    };

    println!();
    println!("  Simple Share — Local LAN Transfer");
    println!("  ─────────────────────────────────────────────");
    println!("  URL     : {base_url}");
    if let Some(t) = token {
        println!("  PIN     : {t}");
    } else {
        println!("  PIN     : disabled (--no-auth)");
    }
    println!("  Config  : {}", config_path.display());
    println!("  ─────────────────────────────────────────────");
    println!("  Scan this QR code on your mobile (same Wi-Fi):");
    println!();

    if let Ok(code) = QrCode::new(qr_url.as_bytes()) {
        let img = code
            .render::<unicode::Dense1x2>()
            .dark_color(unicode::Dense1x2::Light)
            .light_color(unicode::Dense1x2::Dark)
            .quiet_zone(true)
            .build();
        for line in img.lines() {
            println!("  {line}");
        }
    }
    println!();
    println!("  Press Ctrl+C to stop.");
    println!();
}

#[tokio::main]
async fn main() {
    let cli = parse_args();
    let cfg = load_or_init_config(&cli.config_path);
    let lan_ip = detect_lan_ip();
    let token = if cli.no_auth {
        None
    } else {
        Some(generate_token())
    };

    let state = Arc::new(AppState {
        config_path: cli.config_path.clone(),
        config: RwLock::new(cfg),
        lan_ip: lan_ip.clone(),
        port: cli.port,
        token: token.clone(),
    });

    let app = Router::new()
        .route("/", get(serve_index))
        .route("/api/info", get(get_info))
        .route("/api/locations", get(list_locations).post(add_location))
        .route("/api/locations/{id}", delete(delete_location))
        .route("/api/locations/{id}/files", get(list_files))
        .route("/api/locations/{id}/check-existing", post(check_existing))
        .route(
            "/api/locations/{id}/upload",
            put(upload_chunk).delete(abort_upload),
        )
        .route("/api/locations/{id}/download/{filename}", get(download_file))
        .route("/api/locations/{id}/download-zip", post(download_zip))
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], cli.port));
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("Error: could not bind to {addr}: {e}");
            std::process::exit(1);
        }
    };

    print_banner(&lan_ip, cli.port, token.as_deref(), &cli.config_path);

    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
        println!("\n  Shutting down Simple Share…");
    });

    if let Err(e) = server.await {
        eprintln!("Server error: {e}");
        std::process::exit(1);
    }
}
