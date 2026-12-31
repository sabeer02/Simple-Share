# Simple Share

Ultra-lightweight local LAN media & large-file sharing between Ubuntu and mobile devices. Zero cloud, zero third-party storage, single native binary.

## Features
- **Single binary**: Embedded white & light-green web UI (zero Node/React runtime).
- **Saved Locations**: Bookmark your favorite Ubuntu folders (`~/.config/simple-share/locations.json`) and switch targets in one tap.
- **Built for large & bulk media**: 8 MB chunked uploads streamed directly to disk (constant low RAM, auto-retry on Wi-Fi blips, no thumbnail lag).
- **Progressive transfer bar**: Live `Moved` vs `Pending` file counters, active filename, and MB/s speed.
- **Lazy-loaded file browser**: Never auto-loads 1,000+ file directories; loads 50 files at a time with instant search and uncompressed streaming `.zip` batch downloads.
- **QR Code + PIN**: Scan from your phone on the same Wi-Fi to connect immediately.

## Build & Run

```bash
cargo build --release
./target/release/simple-share
```

### Options
```bash
./target/release/simple-share --port 8080       # Custom port (default: 8080)
./target/release/simple-share --no-auth         # Disable 6-char PIN protection
./target/release/simple-share --config /path/to/locations.json
```

### Ubuntu Firewall (if UFW is enabled)
```bash
sudo ufw allow 8080/tcp
```
