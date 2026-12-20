import { useCallback, useEffect, useRef, useState } from "react";
import { api, fmtBytes } from "./lib.js";
import Logo from "./Logo.jsx";

const FORMATS = [
  ["best", "Best (maks)"],
  ["2160", "2160p 4K"],
  ["1440", "1440p 2K"],
  ["1080", "1080p"],
  ["720", "720p"],
  ["480", "480p"],
  ["360", "360p"],
  ["mp3", "MP3 audio"],
  ["m4a", "M4A audio"],
];

const STATUS = {
  queued: "Antre",
  probing: "Mengecek ukuran…",
  downloading: "Mengunduh",
  done: "Selesai",
  raw: "Link langsung siap",
  expired: "Expire",
  error: "Gagal",
};

function countdown(exp, now) {
  const s = Math.max(0, (exp || 0) - now);
  return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
}

export default function Public() {
  const [url, setUrl] = useState("");
  const [format, setFormat] = useState("1080");
  const [proxy, setProxy] = useState("");
  const [probe, setProbe] = useState(null);
  const [jobs, setJobs] = useState([]);
  const [err, setErr] = useState("");
  const [cap, setCap] = useState(0);
  const [ttl, setTtl] = useState(600);
  const [busy, setBusy] = useState("");
  const [now, setNow] = useState(Math.floor(Date.now() / 1000));
  const urlRef = useRef(null);

  const loadJobs = useCallback(async () => {
    try {
      setJobs(await api("/api/jobs"));
    } catch {
      /* diamkan polling */
    }
  }, []);

  useEffect(() => {
    api("/api/info")
      .then((i) => {
        setCap(i.cap_bytes);
        setTtl(i.file_ttl_secs);
      })
      .catch(() => {});
    loadJobs();
    const t = setInterval(() => {
      loadJobs();
      setNow(Math.floor(Date.now() / 1000));
    }, 1000);
    return () => clearInterval(t);
  }, [loadJobs]);

  const selected = probe?.formats.find((f) => f.key === format);

  async function doProbe(targetUrl) {
    const u = (targetUrl ?? url).trim();
    if (!u) return;
    setErr("");
    setBusy("probe");
    try {
      const p = await api("/api/probe", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ url: u, proxy: proxy.trim() || null }),
      });
      setProbe(p);
      setCap(p.cap_bytes);
    } catch (e) {
      setErr(e.message);
    }
    setBusy("");
  }

  async function submit(e) {
    e.preventDefault();
    setErr("");
    setBusy("go");
    try {
      await api("/api/jobs", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ url: url.trim(), format, proxy: proxy.trim() || null }),
      });
      loadJobs();
    } catch (err2) {
      setErr(err2.message);
    }
    setBusy("");
  }

  const goLabel = selected?.over_cap
    ? "Ambil link langsung dari sumber"
    : selected
      ? "Download via server"
      : "Download";
  const modeHint = selected
    ? selected.over_cap
      ? `Format ini ${selected.size_estimated ? "± " : ""}${fmtBytes(selected.estimated_bytes)}, melebihi batas server ${fmtBytes(cap)}. Kamu dikasih link langsung dari sumber (googlevideo).`
      : selected.estimated_bytes
        ? `Estimasi ${selected.size_estimated ? "± " : ""}${fmtBytes(selected.estimated_bytes)}, muat di server.`
        : "Ukuran belum diketahui, server akan menjaga batasnya."
    : "";

  return (
    <div className="wrap">
      <header>
        <div className="logo">
          <Logo />
          Fgsi<span>Tube</span>
        </div>
        <div className="badge">
          {cap ? `Batas file server: ${fmtBytes(cap)} · expire ${Math.round(ttl / 60)} menit` : "memuat batas server…"}
        </div>
      </header>

      <section className="hero">
        <h1>
          Tempel link.
          <br />
          Pilih format. <em>Unduh.</em>
        </h1>
        <p>
          Download video &amp; audio dari YouTube, TikTok, Instagram, dan ratusan situs lain. Sampai
          2160p 4K atau MP3. File di server cuma disimpan {Math.round(ttl / 60)} menit, format raksasa dikasih link
          langsung dari sumber biar server tetap ringan.
        </p>
      </section>

      <main className="card">
        <form onSubmit={submit}>
          <div className="urlrow">
            <input
              type="url"
              ref={urlRef}
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              onPaste={(e) => {
                const text = e.clipboardData.getData("text");
                setTimeout(() => doProbe(text), 50);
              }}
              placeholder="https://www.youtube.com/watch?v=…"
              required
              autoComplete="off"
              spellCheck="false"
            />
            <button type="button" className="ghost" disabled={busy === "probe"} onClick={() => doProbe()}>
              {busy === "probe" ? "Mengecek…" : "Cek format"}
            </button>
            <button type="submit" disabled={busy === "go"}>
              {goLabel}
            </button>
          </div>
          <div className="opts">
            <label htmlFor="format" className="hint" style={{ margin: 0 }}>
              Format
            </label>
            <select id="format" value={format} onChange={(e) => setFormat(e.target.value)}>
              {FORMATS.map(([k, l]) => (
                <option key={k} value={k}>
                  {l}
                </option>
              ))}
            </select>
            <span className="hint" style={{ margin: 0 }}>
              {modeHint}
            </span>
          </div>
          <details>
            <summary>Pakai proxy sendiri (opsional)</summary>
            <input
              type="text"
              value={proxy}
              onChange={(e) => setProxy(e.target.value)}
              placeholder="http://host:port atau socks5://user:pass@host:port"
              autoComplete="off"
              spellCheck="false"
            />
            <p className="hint">
              Kosongkan untuk pakai proxy default server (kalau admin mengaturnya). Proxy kamu hanya
              dipakai untuk request ini.
            </p>
          </details>
          {err && (
            <p className="err" style={{ display: "block" }}>
              {err}
            </p>
          )}
        </form>

        {probe && (
          <div className="probe" style={{ display: "block" }}>
            <div className="probe-head">
              {probe.thumbnail && <img src={probe.thumbnail} alt="" />}
              <div>
                <h3>{probe.title || "(tanpa judul)"}</h3>
                <p>
                  {probe.duration
                    ? `Durasi ${Math.floor(probe.duration / 60)}:${String(Math.floor(probe.duration % 60)).padStart(2, "0")} · `
                    : ""}
                  Batas server {fmtBytes(cap)}
                </p>
              </div>
            </div>
            <div className="fmtgrid">
              {probe.formats.map((f) => (
                <button
                  type="button"
                  key={f.key}
                  className={"fmt" + (f.key === format ? " sel" : "")}
                  onClick={() => setFormat(f.key)}
                >
                  {f.label}
                  <span className="sz">{f.size_estimated && f.estimated_bytes ? "± " : ""}{fmtBytes(f.estimated_bytes)}</span>
                  <span className={"tag " + f.mode}>
                    {f.mode === "raw"
                      ? "RAW · dari sumber"
                      : f.mode === "server"
                        ? "SERVER · direct"
                        : "CEK SAAT DOWNLOAD"}
                  </span>
                </button>
              ))}
            </div>
            <p className="hint">
              Label <b>SERVER</b> = diunduhkan server kami, link direct, expire {Math.round(ttl / 60)} menit. Label{" "}
              <b>RAW</b> = ukuran melebihi batas server, kamu download langsung dari sumber.
            </p>
          </div>
        )}
      </main>

      <h2 className="sec">Antrean &amp; hasil</h2>
      <div>
        {jobs.length === 0 && (
          <div className="empty">Belum ada download. Tempel URL di atas buat mulai.</div>
        )}
        {jobs.map((j) => (
          <JobCard key={j.id} job={j} now={now} reload={loadJobs} setErr={setErr} />
        ))}
      </div>

      <h2 className="sec">Kenapa FgsiTube</h2>
      <div className="feat">
        <div>
          <h3>Sampai 4K</h3>
          <p>Format 2160p, 1440p, 1080p sampai 360p, plus MP3/M4A. Ukuran tiap format kelihatan sebelum download.</p>
        </div>
        <div>
          <h3>Server tetap ringan</h3>
          <p>Batas file server otomatis mengikuti RAM. Yang kegedean tidak dipaksa lewat server, langsung dikasih URL mentah dari sumber.</p>
        </div>
        <div>
          <h3>Privasi {Math.round(ttl / 60)} menit</h3>
          <p>File hasil otomatis terhapus {Math.round(ttl / 60)} menit setelah selesai. Tidak disimpan selamanya, tidak menumpuk.</p>
        </div>
      </div>
      <footer>
        FgsiTube — gunakan hanya untuk konten yang kamu punya hak untuk mengunduh. Hormati hak cipta
        dan ketentuan tiap platform.
      </footer>
    </div>
  );
}

function JobCard({ job: j, now, reload, setErr }) {
  const pct = Math.round(j.progress || 0);
  const pillCls = j.status === "done" || j.status === "raw" ? "ok" : j.status === "error" ? "bad" : "";
  async function del() {
    await fetch("/api/jobs/" + j.id, { method: "DELETE" });
    reload();
  }
  async function retry() {
    try {
      await api("/api/jobs/" + j.id + "/retry", { method: "POST" });
    } catch (e) {
      setErr(e.message);
    }
    reload();
  }
  return (
    <article className="job">
      <div className="job-top">
        {j.thumbnail && <img src={j.thumbnail} alt="" />}
        <div style={{ flex: 1, minWidth: 0 }}>
          <h4>{j.title || j.url}</h4>
          <div className="meta">
            {j.format} · {j.url}
          </div>
          <div className="bar">
            <i style={{ width: pct + "%" }} />
          </div>
          <div className="meta">
            <span className={"pill " + pillCls}>{STATUS[j.status] || j.status}</span> {pct}%
            {j.speed ? " · " + j.speed : ""}
            {j.eta ? " · ETA " + j.eta : ""}
            {j.estimated_bytes ? " · estimasi " + (j.size_estimated ? "± " : "") + fmtBytes(j.estimated_bytes) : ""}
          </div>
          <div className="row">
            {j.status === "done" && (
              <>
                <a href={j.file_url || `/api/jobs/${j.id}/file`}>
                  <button className="small">Download file ({fmtBytes(j.file_size)})</button>
                </a>
                {j.filename && <span className="meta">{j.filename}</span>}
                <span className="pill warn">expire dalam {countdown(j.expires_at, now)}</span>
              </>
            )}
            {j.status === "raw" && (
              <>
                <span className="pill warn">
                  Terlalu besar untuk server ({j.size_estimated ? "± " : ""}{fmtBytes(j.estimated_bytes)} &gt; {fmtBytes(j.cap_bytes)}), ini link langsung dari sumber:
                  — download langsung dari sumber:
                </span>
                <div className="rawlinks">
                  {(j.raw_urls || []).length ? (
                    j.raw_urls.map((r, i) => (
                      <a key={i} href={r.url} target="_blank" rel="noopener noreferrer">
                        {r.label} — buka link mentah
                      </a>
                    ))
                  ) : (
                    <span className="meta">URL mentah tidak tersedia, coba format lebih kecil.</span>
                  )}
                </div>
              </>
            )}
            {(j.status === "error" || j.status === "expired") && (
              <button className="small ghost" onClick={retry}>
                Coba lagi
              </button>
            )}
            {j.error && <span className="pill bad">{j.error}</span>}
            <button className="small ghost" onClick={del}>
              Hapus
            </button>
          </div>
        </div>
      </div>
    </article>
  );
}
