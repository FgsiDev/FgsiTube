import { useCallback, useEffect, useRef, useState } from "react";
import { api, fmtBytes, fmtDur, fmtTime } from "./lib.js";
import Logo from "./Logo.jsx";

const TABS = [
  ["overview", "Overview"],
  ["status", "Status server"],
  ["logs", "Logs server"],
  ["reqlogs", "Logs request"],
  ["settings", "Pengaturan"],
];

export default function Admin() {
  const [authed, setAuthed] = useState(false);
  const [token, setToken] = useState("");
  const [loginErr, setLoginErr] = useState("");
  const [tab, setTab] = useState("overview");
  const [data, setData] = useState(null);

  const refresh = useCallback(async () => {
    const [ov, st, logs, reqs, jobs, set] = await Promise.all([
      api("/adm/api/overview"),
      api("/adm/api/status"),
      api("/adm/api/logs"),
      api("/adm/api/request-logs"),
      api("/adm/api/jobs"),
      api("/adm/api/settings"),
    ]);
    setData({ ov, st, logs, reqs, jobs, set });
    setAuthed(true);
  }, []);

  useEffect(() => {
    refresh().catch(() => setAuthed(false));
  }, [refresh]);

  useEffect(() => {
    if (!authed) return;
    const t = setInterval(() => refresh().catch(() => {}), 10000);
    return () => clearInterval(t);
  }, [authed, refresh]);

  async function login(e) {
    e.preventDefault();
    setLoginErr("");
    try {
      await api("/adm/api/login", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ token }),
      });
      refresh();
    } catch (err) {
      setLoginErr(err.message);
    }
  }

  async function logout() {
    await fetch("/adm/api/logout", { method: "POST" });
    location.reload();
  }

  if (!authed) {
    return (
      <div className="wrap admin-wrap">
        <div className="card login">
          <div className="logo">
            <Logo />
            Fgsi<span>Tube</span>
          </div>
          <h1 style={{ marginTop: 18 }}>Login admin</h1>
          <p className="muted">
            Masukkan token admin dari file <code>admin-token.txt</code> atau console server.
          </p>
          <form onSubmit={login}>
            <input
              type="password"
              value={token}
              onChange={(e) => setToken(e.target.value)}
              placeholder="Token admin"
              autoComplete="current-password"
              required
            />
            <button style={{ width: "100%", marginTop: 12 }} type="submit">
              Masuk
            </button>
            {loginErr && (
              <p className="err" style={{ display: "block" }}>
                {loginErr}
              </p>
            )}
          </form>
        </div>
      </div>
    );
  }

  if (!data) return <div className="wrap admin-wrap"><p className="muted">Memuat…</p></div>;
  const { ov, st, logs, reqs, jobs, set } = data;
  const ramPct = st.ram_total ? Math.round((st.ram_used / st.ram_total) * 100) : 0;
  const diskPct = st.disk_total ? Math.round(((st.disk_total - st.disk_free) / st.disk_total) * 100) : 0;

  return (
    <div className="wrap admin-wrap">
      <header className="admin-head">
        <div className="logo">
          <Logo />
          Fgsi<span>Tube</span>&nbsp;Admin
        </div>
        <div className="head-actions">
          <button className="ghost small" onClick={() => refresh().catch(() => {})}>
            Refresh
          </button>
          <button className="ghost small" onClick={logout}>
            Logout
          </button>
        </div>
      </header>
      <nav className="tabs" aria-label="Menu admin">
        {TABS.map(([k, l]) => (
          <button key={k} className={tab === k ? "on" : ""} onClick={() => setTab(k)}>
            {l}
          </button>
        ))}
      </nav>

      {tab === "overview" && (
        <section>
          <div className="grid">
            <Stat v={ov.downloads_created} l="Total download dibuat" />
            <Stat v={ov.downloads_done} l="Sukses via server" />
            <Stat v={ov.downloads_raw} l="Raw URL (terlalu besar)" />
            <Stat v={ov.downloads_failed} l="Gagal" />
            <Stat v={ov.queued} l="Antre" />
            <Stat v={ov.active} l="Sedang jalan" />
            <Stat v={fmtBytes(ov.bytes_downloaded)} l="Total byte terdownload" />
            <Stat v={ov.total_requests} l="Total request" />
            <Stat v={ov.unique_ips} l="Unik IP (perkiraan)" />
            <Stat v={`${ov.stored_files} file · ${fmtBytes(ov.stored_bytes)}`} l="File tersimpan sekarang" />
            <Stat v={fmtBytes(ov.cap_bytes)} l="Batas file server (cap)" />
            <Stat v={fmtDur(ov.uptime_secs)} l={`Uptime · v${ov.version}`} />
          </div>
          <div className="card">
            <h3 className="card-title">Job terakhir</h3>
            {jobs.length === 0 && <p className="muted">Belum ada job.</p>}
            <div className="item-list">
              {jobs.slice(0, 30).map((j) => (
                <article className="item-card" key={j.id}>
                  <div className="item-head">
                    <strong className="item-title">{j.title || j.url}</strong>
                    <span className={"pill status-" + j.status}>{j.status}</span>
                  </div>
                  <dl className="kv">
                    <div><dt>ID</dt><dd>{j.id}</dd></div>
                    <div><dt>Format</dt><dd>{j.format}</dd></div>
                    <div><dt>Mode</dt><dd>{j.mode}</dd></div>
                    <div><dt>Ukuran</dt><dd>{fmtBytes(j.file_size ?? j.estimated_bytes)}</dd></div>
                  </dl>
                </article>
              ))}
            </div>
          </div>
        </section>
      )}

      {tab === "status" && (
        <section>
          <div className="grid">
            <div className="stat">
              <b>{fmtBytes(st.ram_used)} / {fmtBytes(st.ram_total)}</b>
              <span>RAM terpakai ({ramPct}%)</span>
              <div className="meter"><i style={{ width: ramPct + "%" }} /></div>
            </div>
            <div className="stat">
              <b>{fmtBytes(st.disk_free)} bebas</b>
              <span>Disk folder download ({diskPct}% terpakai dari {fmtBytes(st.disk_total)})</span>
              <div className="meter"><i style={{ width: diskPct + "%" }} /></div>
            </div>
            <Stat v={(st.loadavg || []).join(" / ") || "-"} l="CPU load average 1/5/15m" />
            <Stat v={`${st.active_workers} / ${st.max_concurrent}`} l="Worker aktif / maks" />
            <Stat v={fmtBytes(st.cap_bytes)} l={`Cap efektif (${st.max_file_percent}% x RAM ${fmtBytes(st.ram_total)} = ${fmtBytes(st.cap_from_ram_bytes)}${st.max_file_bytes ? ", override absolut" : ", setelah batas disk"})`} />
            <Stat v={Math.round(st.file_ttl_secs / 60) + " menit"} l="TTL file" />
            <Stat v={(st.session_hours || 12) + " jam"} l="Durasi session admin" />
          </div>
          <div className="card">
            <h3 className="card-title">Detail</h3>
            <dl className="kv kv-wide">
              <div><dt>Versi</dt><dd>v{st.version}</dd></div>
              <div><dt>Uptime</dt><dd>{fmtDur(st.uptime_secs)}</dd></div>
              <div><dt>Folder download</dt><dd>{st.download_dir}</dd></div>
              <div><dt>Proxy pool (redacted)</dt><dd>{(st.proxy_pool || []).join(", ") || "(kosong)"}</dd></div>
              <div><dt>Proxy env aktif</dt><dd>{st.env_proxy_active ? "ya" : "tidak"}</dd></div>
              <div><dt>Folder cookies platform</dt><dd>{st.cookies_dir || "-"}</dd></div>
              <div>
                <dt>Cookies platform terpasang</dt>
                <dd>{(st.platform_cookies || []).join(", ") || "(belum ada)"}</dd>
              </div>
            </dl>
          </div>
        </section>
      )}

      {tab === "logs" && (
        <div className="card">
          <h3 className="card-title">Logs server</h3>
          {logs.length === 0 && <p className="muted">Belum ada log.</p>}
          <div className="item-list">
            {logs.map((l, i) => (
              <article className="item-card log-item" key={i}>
                <div className="item-head">
                  <span className="muted">{fmtTime(l.ts)}</span>
                  <span className={"pill lv-" + l.level}>{l.level}</span>
                </div>
                <p className="log-msg">{l.message}</p>
              </article>
            ))}
          </div>
        </div>
      )}

      {tab === "reqlogs" && (
        <div className="card">
          <h3 className="card-title">Logs request</h3>
          {reqs.length === 0 && <p className="muted">Belum ada request.</p>}
          <div className="item-list">
            {reqs.map((r, i) => (
              <article className="item-card" key={i}>
                <div className="item-head">
                  <strong className="item-title mono">{r.method} {r.path}</strong>
                  <span className="pill">{r.status}</span>
                </div>
                <dl className="kv">
                  <div><dt>Waktu</dt><dd>{fmtTime(r.ts)}</dd></div>
                  <div><dt>Durasi</dt><dd>{r.duration_ms} ms</dd></div>
                  <div><dt>IP</dt><dd>{r.ip}</dd></div>
                  <div><dt>Negara</dt><dd>{r.country || "-"}</dd></div>
                </dl>
              </article>
            ))}
          </div>
        </div>
      )}

      {tab === "settings" && <Settings initial={set} refresh={refresh} />}
    </div>
  );
}

function Stat({ v, l }) {
  return (
    <div className="stat">
      <b>{v}</b>
      <span>{l}</span>
    </div>
  );
}

function Toggle({ checked, onChange, label }) {
  return (
    <label className="switch">
      <input type="checkbox" checked={checked} onChange={(e) => onChange(e.target.checked)} />
      <span className="switch-track" aria-hidden="true"><span className="switch-thumb" /></span>
      <span className="switch-label">{label}</span>
    </label>
  );
}

function PlatformCard({ platform, active, onToggle }) {
  const [cookies, setCookies] = useState(platform.cookies || { installed: false, lines: 0 });
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const [ok, setOk] = useState("");
  const fileRef = useRef(null);

  // Status cookies dari server bisa berubah setelah refresh berkala;
  // jangan timpa kalau admin sedang mengetik.
  useEffect(() => {
    if (!text) setCookies(platform.cookies || { installed: false, lines: 0 });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [platform.cookies?.installed, platform.cookies?.lines, platform.cookies?.modified_at]);

  async function saveCookies(content) {
    setErr("");
    setOk("");
    if (!content.trim()) {
      setErr("Cookies masih kosong. Paste isi cookies.txt atau upload file-nya dulu.");
      return;
    }
    setBusy(true);
    try {
      const r = await api(`/adm/api/platforms/${platform.key}/cookies`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ content }),
      });
      setCookies(r.cookies);
      setText("");
      setOk(`Cookies ${platform.label} tersimpan (${r.cookies.lines} baris cookie).`);
    } catch (e) {
      setErr(e.message);
    } finally {
      setBusy(false);
    }
  }

  async function onFile(e) {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file) return;
    if (file.size > 2 * 1024 * 1024) {
      setErr("File cookies terlalu besar, maks 2 MB.");
      return;
    }
    const content = await file.text();
    setText(content);
    saveCookies(content);
  }

  async function deleteCookies() {
    setErr("");
    setOk("");
    setBusy(true);
    try {
      const r = await api(`/adm/api/platforms/${platform.key}/cookies`, { method: "DELETE" });
      setCookies(r.cookies);
      setOk(`Cookies ${platform.label} dihapus.`);
    } catch (e) {
      setErr(e.message);
    } finally {
      setBusy(false);
    }
  }

  return (
    <article className={"platform-card" + (active ? "" : " inactive")}>
      <div className="item-head">
        <strong className="platform-name">{platform.label}</strong>
        <Toggle checked={active} onChange={onToggle} label={active ? "Aktif" : "Nonaktif"} />
      </div>
      <p className="hint" style={{ marginTop: 8 }}>
        {cookies.installed
          ? `Cookies terpasang · ${cookies.lines} baris cookie${cookies.modified_at ? " · diubah " + fmtTime(cookies.modified_at) : ""}`
          : "Cookies belum dipasang."}
      </p>
      <details className="cookies-box">
        <summary>{cookies.installed ? "Ganti cookies" : "Pasang cookies"}</summary>
        <p className="hint">
          Paste isi <code>cookies.txt</code> format Netscape dari akun {platform.label} kamu,
          atau upload file-nya. Isi cookies tidak ditampilkan lagi setelah tersimpan.
        </p>
        <textarea
          value={text}
          onChange={(e) => setText(e.target.value)}
          placeholder={"# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSID\t..."}
          rows={5}
          spellCheck={false}
        />
        <div className="row">
          <button type="button" className="small" disabled={busy} onClick={() => saveCookies(text)}>
            Simpan cookies
          </button>
          <button type="button" className="small ghost" disabled={busy} onClick={() => fileRef.current?.click()}>
            Upload cookies.txt
          </button>
          <input
            ref={fileRef}
            type="file"
            accept=".txt,text/plain"
            className="hidden"
            onChange={onFile}
          />
          {cookies.installed && (
            <button type="button" className="small ghost danger" disabled={busy} onClick={deleteCookies}>
              Hapus cookies
            </button>
          )}
        </div>
      </details>
      {err && <p className="err" style={{ display: "block" }}>{err}</p>}
      {ok && <p className="okmsg" style={{ display: "block" }}>{ok}</p>}
    </article>
  );
}

function Settings({ initial, refresh }) {
  const [proxies, setProxies] = useState((initial.proxies || []).join("\n"));
  const [ips, setIps] = useState((initial.blocked_ips || []).join("\n"));
  const [countries, setCountries] = useState((initial.blocked_countries || []).join("\n"));
  const [domains, setDomains] = useState((initial.blocked_domains || []).join("\n"));
  const [activePlatforms, setActivePlatforms] = useState(
    initial.active_platforms || (initial.platforms || []).map((p) => p.key)
  );
  const [allowOther, setAllowOther] = useState(initial.allow_other_sites !== false);
  const [percent, setPercent] = useState(initial.max_file_percent ?? "");
  const [abs, setAbs] = useState(initial.max_file_bytes ?? "");
  const [ttlMins, setTtlMins] = useState(initial.file_ttl_mins ?? "");
  const [sessionHours, setSessionHours] = useState(initial.session_hours ?? "");
  const [err, setErr] = useState("");
  const [ok, setOk] = useState("");

  const lines = (s) => s.split("\n").map((x) => x.trim()).filter(Boolean);

  async function save(e) {
    e.preventDefault();
    setErr("");
    setOk("");
    try {
      const r = await api("/adm/api/settings", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          proxies: lines(proxies),
          blocked_ips: lines(ips),
          blocked_countries: lines(countries),
          blocked_domains: lines(domains),
          active_platforms: activePlatforms,
          allow_other_sites: allowOther,
          max_file_percent: percent === "" ? null : Number(percent),
          max_file_bytes: abs === "" ? null : Number(abs),
          file_ttl_mins: ttlMins === "" ? null : Number(ttlMins),
          session_hours: sessionHours === "" ? null : Number(sessionHours),
        }),
      });
      setOk("Tersimpan. Cap efektif: " + fmtBytes(r.effective_cap_bytes));
      refresh().catch(() => {});
    } catch (err2) {
      setErr(err2.message);
    }
  }

  return (
    <form onSubmit={save} className="settings-form">
      <section className="card">
        <h3 className="card-title">Active platform</h3>
        <p className="hint" style={{ marginTop: 0 }}>
          Platform yang aktif boleh didownload user. Platform nonaktif ditolak dengan pesan jelas.
          Tiap platform bisa dipasang cookies sendiri, dipakai otomatis saat probe dan download
          dari platform itu. Perubahan toggle berlaku setelah tombol Simpan pengaturan ditekan;
          cookies tersimpan langsung per platform.
        </p>
        <div className="platform-grid">
          {(initial.platforms || []).map((p) => (
            <PlatformCard
              key={p.key}
              platform={p}
              active={activePlatforms.includes(p.key)}
              onToggle={(on) =>
                setActivePlatforms(on ? [...activePlatforms, p.key] : activePlatforms.filter((x) => x !== p.key))
              }
            />
          ))}
        </div>
        <div className="other-sites">
          <Toggle
            checked={allowOther}
            onChange={setAllowOther}
            label="Situs lain di luar daftar platform tetap boleh"
          />
          <p className="hint">
            Kalau dimatikan, hanya platform aktif di atas yang boleh. Block domain/IP/negara di bawah
            tetap berlaku untuk semuanya.
          </p>
        </div>
      </section>

      <div className="cols">
        <section className="card">
          <h3 className="card-title">Proxy dan block</h3>
          <label>Proxy pool server (satu per baris, round-robin)</label>
          <textarea value={proxies} onChange={(e) => setProxies(e.target.value)} placeholder={"http://host:port\nsocks5://user:pass@host:port"} />
          <p className="hint">Kosong = pakai env YTDLP_PROXY kalau ada. User tetap bisa pasang proxy sendiri per download.</p>
          <label>Block IP (satu per baris, boleh CIDR /24 atau prefix 1.2.3.)</label>
          <textarea value={ips} onChange={(e) => setIps(e.target.value)} placeholder={"203.0.113.7\n198.51.100.0/24"} />
          <label>Block negara (kode CF-IPCountry, mis. RU, CN)</label>
          <textarea value={countries} onChange={(e) => setCountries(e.target.value)} placeholder={"RU\nCN"} style={{ minHeight: 56 }} />
          <p className="hint">
            Negara dibaca dari header Cloudflare. Halaman login admin dikecualikan dari block IP/negara
            biar kamu tidak terkunci; login tetap pakai token + rate limit.
          </p>
          <label>Block domain / URL (satu per baris)</label>
          <textarea value={domains} onChange={(e) => setDomains(e.target.value)} placeholder={"contoh.com\nspam-site"} />
        </section>

        <section className="card">
          <h3 className="card-title">Batas dan durasi</h3>
          <label>Batas file server: persen RAM (%)</label>
          <input type="number" min="1" max="95" step="1" value={percent} onChange={(e) => setPercent(e.target.value)} placeholder="50 (default)" />
          <p className="hint">Otomatis: cap = persen x RAM total server (terdeteksi sendiri). RAM 2GB + 50% = 1GB, RAM 128GB + 50% = 64GB. Persen 1-95%, perubahan langsung berlaku tanpa restart, juga dibatasi 80% disk bebas.</p>
          <label>Batas file absolut (byte, kosong = ikut persen)</label>
          <input type="number" min="0" step="1" value={abs} onChange={(e) => setAbs(e.target.value)} placeholder="mis. 1073741824" />
          <p className="hint">Cap efektif sekarang: {fmtBytes(initial.effective_cap_bytes)}</p>
          <label>Expired file hasil (menit)</label>
          <input type="number" min="1" max="10080" step="1" value={ttlMins} onChange={(e) => setTtlMins(e.target.value)} placeholder="10 (default)" />
          <p className="hint">Berlaku untuk file yang selesai setelah diubah; file lama tetap jadwal expire awalnya. Aktif sekarang: {Math.round((initial.effective_file_ttl_secs || 600) / 60)} menit.</p>
          <label>Durasi login/session admin (jam)</label>
          <input type="number" min="1" max="720" step="1" value={sessionHours} onChange={(e) => setSessionHours(e.target.value)} placeholder="12 (default)" />
          <p className="hint">Berlaku untuk login berikutnya. Aktif sekarang: {initial.effective_session_hours || 12} jam.</p>
        </section>
      </div>

      <div className="card save-bar">
        <button type="submit">Simpan pengaturan</button>
        {err && <p className="err" style={{ display: "block" }}>{err}</p>}
        {ok && <p className="okmsg" style={{ display: "block" }}>{ok}</p>}
      </div>
    </form>
  );
}
