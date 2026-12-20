export async function api(path, opts) {
  const r = await fetch(path, opts);
  const d = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(d.error || "HTTP " + r.status);
  return d;
}

export function fmtBytes(n) {
  if (n == null) return "ukuran tidak diketahui";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) {
    n /= 1024;
    i++;
  }
  return n.toFixed(n >= 100 ? 0 : 1) + " " + u[i];
}

export const fmtDur = (s) => {
  s = Math.floor(s || 0);
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  return (d ? d + "h " : "") + (h ? h + "j " : "") + m + "m";
};

export const fmtTime = (ts) => new Date(ts * 1000).toLocaleString("id-ID");
