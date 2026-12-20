# FgsiTube

![FgsiTube](frontend/public/og-image.svg)

Web downloader custom mirip MeTube: **frontend React** (Vite, JSX tanpa
TypeScript) + **backend full Rust** (axum + tokio). Hasil build frontend
di-embed ke binary Rust, jadi deploy tetap satu binary. Download dikerjakan
yt-dlp sebagai subprocess.

## Download binary (tanpa build)

Ambil binary sesuai platform dari
[Releases](https://github.com/FgsiDev/FgsiTube/releases): satu file
standalone, tampilan web sudah ada di dalamnya, tidak perlu file lain.
Tetap butuh `yt-dlp` dan `ffmpeg` terinstall di mesin tujuan.

```bash
chmod +x fgsitube-linux-x86_64
./fgsitube-linux-x86_64
# buka http://localhost:8081
# admin tersembunyi di http://localhost:8081/adm/login
# token admin tercetak di console dan tersimpan di admin-token.txt
```

Platform yang di-build GitHub Actions: Linux x86_64, Linux aarch64,
Windows x86_64, macOS arm64, macOS x86_64.

## Fitur publik

- Tempel URL (YouTube, TikTok, Instagram, ratusan situs yt-dlp), klik
  **Cek format**: judul, thumbnail, durasi, dan ukuran tiap format tampil.
- Format: Best, 2160p 4K, 1440p, 1080p, 720p, 480p, 360p, MP3, M4A.
- Antrean dengan progress persen/speed/ETA, download hasil, hapus, retry.
- User bisa pasang proxy sendiri per download
  (`http://`, `https://`, `socks5://`, `socks5h://`), atau kosongkan untuk
  proxy default/pool dari server.
- **File hasil expire 10 menit** (bisa diatur admin), lalu auto-terhapus.
  Countdown tampil di UI.
- **URL download seperti MeTube asli**: `https://domain/file/<nama judul>.mp4`
  (atau `.mp3`/`.m4a`/`.webm` sesuai format). File hasil disimpan di
  folder download dengan nama judul bersih itu dan diserve mentah apa
  adanya — tanpa header `Content-Disposition: attachment` paksa, browser
  menentukan nama simpan dari URL-nya. Dukung `Range` request, jadi
  video bisa diputar/seek langsung di browser. Kalau dua job judulnya
  sama persis, yang belakangan dapat suffix ` (<id job>)` sebelum
  ekstensi supaya tidak saling menimpa. API job memberikan URL ini di
  field `file_url`; route lama `/api/jobs/{id}/file` tetap ada sebagai
  redirect ke `/file/...`. File yang sudah expire balas `410`, yang
  sudah dihapus `404`. `/file/` di-disallow di `robots.txt`.
- SEO: meta/OG/Twitter card, canonical, JSON-LD, `/robots.txt`,
  `/sitemap.xml`, `/llms.txt` (set `BASE_URL` untuk URL absolut).
- Icon/thumbnail: logo SVG (play + panah download, hijau di atas gelap)
  di header publik/admin, `favicon.svg`/`.ico`/PNG 16+32,
  `apple-touch-icon.png` 180, PWA `icon-192.png`/`icon-512.png` +
  maskable 512 + `site.webmanifest`, dan thumbnail sosial
  `/og-image.png` 1200×630 untuk `og:image`/`twitter:image`. Semua di
  `frontend/public/`, ter-embed ke binary bersama dist.

## Batas ukuran otomatis (persen RAM) + raw URL

- Server mendeteksi RAM total sendiri. Cap file server =
  **persen × RAM total**, default **50%** (RAM 2GB → cap 1GB,
  RAM 128GB → cap 64GB), juga dibatasi 80% disk bebas folder download.
- Persen bisa diubah di admin (1–95%), persist, langsung berlaku tanpa
  restart. Env `MAX_FILE_PERCENT` hanya nilai awal; setting admin menang.
  `MAX_FILE_BYTES` (env/admin) override absolut kalau diset.
- Sebelum download, server probe `yt-dlp -J` untuk estimasi ukuran format
  terpilih (video+audio). Ukuran dihitung berlapis: `filesize` persis ->
  `filesize_approx` -> bitrate (`vbr`/`tbr` video + `abr` audio pasangan)
  x durasi + margin 5%, ditandai `±` di UI (`size_estimated` di API).
  Format video-only YouTube yang `filesize`-nya null tetap dapat estimasi.
  Kalau JSON tidak memberi apa-apa, opsi terakhir HEAD/Range ke URL format
  untuk `content-length` (maks 6 URL, timeout 5 detik, dilewati kalau user
  pakai proxy sendiri; URL bertanda tangan tidak pernah di-log).
  - Estimasi **≤ cap** → download di server, tombol = direct dari server,
    file expire sesuai TTL.
  - Estimasi **> cap** → **tidak** download di server. User dikasih URL
    mentah langsung dari sumber (mis. googlevideo; video dan audio terpisah
    ditampilkan apa adanya dengan label, plus alternatif format progressive
    gabungan satu link kalau ada). UI menandai format itu `RAW` sejak cek
    format, dan backend menolak memaksa lewat server.
  - Ukuran tidak diketahui → download dijaga `--max-filesize` sebesar cap;
    kalau ternyata lewat, otomatis dialihkan jadi raw URL.

## Admin tersembunyi

- Login di **`/adm/login`**. `/adm` saja = **404**, semua API admin tanpa
  auth juga **404** (stealth, bukan 401).
- Token dibuat otomatis saat pertama jalan: dicetak di console dan disimpan
  di `admin-token.txt` (chmod 600). Env `ADMIN_TOKEN` bisa override.
  `ADMIN_TOKEN_FILE` mengubah lokasi file token.
- Session cookie HttpOnly + SameSite=Lax + Path=/ + Max-Age persisten,
  durasi default 12 jam (env `SESSION_HOURS`, bisa diubah admin 1–720
  jam, berlaku login berikutnya). Session **persist di disk**
  (`data/sessions.json` secara default, atau `sessions.json` di sebelah
  `CONFIG_FILE`; env `SESSIONS_FILE` mengubah lokasinya, file chmod 600,
  folder 700), jadi restart server tidak memaksa login ulang sebelum
  durasi session habis. Yang disimpan hanya hash SHA-256 session id +
  waktu buat/expire, tidak pernah token mentah. Logout menghapus session
  dari disk juga. Login rate-limited (5 gagal/10 menit per IP).
- **Overview**: total download, sukses, raw, gagal, antre, sedang jalan,
  total byte, total request, unik IP, file tersimpan, uptime, versi.
- **Status server**: RAM total/terpakai, disk bebas/total, CPU load,
  worker aktif, persen cap aktif, cap dari RAM, cap efektif setelah disk,
  TTL file, durasi session.
- **Logs server** dan **logs request/response** (method, path, status,
  durasi, IP, negara CF). Token/cookie/password proxy tidak pernah di-log
  (proxy di-redact).
- **Pengaturan** (persist `fgsitube-config.json`, chmod 600, langsung
  berlaku): proxy pool lebih dari 1 (round-robin), block IP (persis,
  prefix, CIDR IPv4), block negara (`CF-IPCountry`), block domain/URL,
  **Active platform** (lihat di bawah), persen cap, cap absolut,
  **expired file (menit, default 10, berlaku file baru; file lama tetap
  jadwal awalnya)**, **durasi session login (jam)**.
- Tampilan admin responsif: di HP, job/log/request tampil sebagai kartu
  label-nilai yang lega (bukan tabel mepet), tab bisa digeser horizontal.
- Halaman login admin dikecualikan dari block IP/negara supaya admin tidak
  terkunci permanen; login tetap dilindungi token + rate limit.

## Active platform + cookies per platform

- Daftar platform terdaftar: YouTube, TikTok, Instagram, Facebook,
  X/Twitter, Twitch, Vimeo, Reddit, Dailymotion, SoundCloud. Semuanya
  **aktif secara default**. Di Pengaturan > **Active platform**, admin
  mengatur toggle aktif/nonaktif per platform (berlaku setelah Simpan
  pengaturan). URL dari platform nonaktif ditolak saat cek format dan
  saat submit, dengan pesan jelas.
- Situs lain di luar daftar (generic yt-dlp) tetap boleh secara default;
  ada toggle "Situs lain di luar daftar platform tetap boleh" untuk
  mematikannya. Block domain/IP/negara tetap berlaku untuk semua.
- **Cookies per platform**: di kartu tiap platform, paste isi
  `cookies.txt` format Netscape atau upload file `.txt`-nya (maks 2 MB),
  lalu Simpan cookies. Tersimpan per platform di folder cookies
  (`data/cookies/<platform>.cookies.txt` secara default; kalau
  `CONFIG_FILE` di folder lain, folder `cookies` di sebelah config;
  env `COOKIES_DIR` mengubah lokasinya), file chmod 600, folder 700.
  Saat probe/download, platform terdeteksi dari host URL dan yt-dlp
  memakai `--cookies` file platform itu. Platform tanpa cookies memakai
  fallback env `COOKIES_FILE` global kalau ada.
- Isi cookies tidak pernah ditampilkan lagi di UI, API, status, atau log.
  UI hanya menunjukkan status: terpasang, jumlah baris cookie, dan kapan
  diubah. Ada tombol Hapus cookies per platform. Cookies itu setara
  sesi login akun kamu: jangan commit ke git, jangan masukkan ke zip,
  dan pakai akun yang memang rela dipakai untuk download.
- **Migrasi config lama**: config v0.2 memakai `blocked_platforms`.
  Saat start, itu dimigrasikan ke `active_platforms` (platform yang dulu
  diblokir menjadi nonaktif, sisanya aktif) dan ditulis ke logs server
  sebagai peringatan, tidak diam-diam. Config yang disimpan sesudahnya
  hanya menulis `active_platforms`, `blocked_platforms` tidak dipakai
  lagi. Kalau tidak ada config sama sekali, semua platform aktif.

## Build & jalan

Kebutuhan runtime: `yt-dlp` di PATH (atau `YT_DLP_PATH`) dan `ffmpeg`.

```bash
# 1) Generate icon PNG dari SVG (butuh librsvg + ImageMagick)
bash scripts/generate-icons.sh

# 2) Build frontend React
cd frontend
npm install
npm run build
cd ..

# 3) Build backend Rust (frontend/dist ter-embed)
cargo build --release

# 4) Jalan
./target/release/fgsitube
# buka http://localhost:8081
```

Dev frontend saja: `cd frontend && npm run dev` (proxy API ke :8081).

Docker (multi-stage node → rust → runtime):

```bash
docker build -t fgsitube .
docker run -p 8081:8081 -v "$PWD/downloads:/downloads" -v "$PWD/data:/data" \
  -e ADMIN_TOKEN_FILE=/data/admin-token.txt -e CONFIG_FILE=/data/fgsitube-config.json \
  fgsitube
```

## Env

| Env | Default | Keterangan |
|---|---|---|
| `PORT` | `8081` | Port HTTP |
| `DOWNLOAD_DIR` | `./downloads` | Folder file hasil |
| `YT_DLP_PATH` | `yt-dlp` | Path binary yt-dlp |
| `YTDLP_PROXY` | — | Proxy default awal (pool admin menang) |
| `COOKIES_FILE` | — | Cookies global fallback (platform tanpa cookies sendiri) |
| `COOKIES_DIR` | `data/cookies` / sebelah config | Folder cookies per platform |
| `MAX_CONCURRENT` | `2` | Download bersamaan maks |
| `FILE_TTL_SECS` | `600` | Expire file awal (admin menang) |
| `SESSION_HOURS` | `12` | Durasi session awal (admin menang) |
| `MAX_FILE_PERCENT` | `50` | Persen cap awal, 1–95 (admin menang) |
| `MAX_FILE_BYTES` | — | Cap absolut awal (admin menang) |
| `RAM_TOTAL_BYTES` | deteksi | Override RAM total (tes/non-Linux) |
| `ADMIN_TOKEN` | generate | Token admin |
| `ADMIN_TOKEN_FILE` | `admin-token.txt` | File token |
| `CONFIG_FILE` | `fgsitube-config.json` | File pengaturan admin |
| `SESSIONS_FILE` | `data/sessions.json` / sebelah config | File session admin persist (hash saja) |
| `BASE_URL` | dari Host | Base URL canonical/sitemap, mis. `https://dl.contoh.com` |

## Keamanan

- Jangan expose ke publik tanpa HTTPS (reverse proxy/Cloudflare). Token
  admin, config (proxy credential), file session admin, dan cookies per
  platform: jaga file-nya (chmod 600), jangan commit ke git, jangan
  masukkan ke zip.
- URL divalidasi http/https, yt-dlp dipanggil dengan args array (tanpa
  shell), serve file anti path-traversal.
- Antrean/stats/logs di memori: restart = daftar hilang. File hasil yang
  tertinggal di folder download (orphan, tidak lagi terdaftar) tetap
  auto-terhapus sweeper begitu umur file (mtime) lewat TTL, sama seperti
  file job yang expire.
- Gunakan hanya untuk konten yang kamu punya hak untuk mengunduh.

## Lisensi

MIT, lihat [LICENSE](LICENSE).
