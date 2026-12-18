// Calls to /api/bench. Every response is the server's {data, error} envelope.

// The CSRF token belongs to the browser's session and comes from
// /api/whoami. (The token the server writes into the page's HTML is empty:
// page requests are served outside the session middleware.)
let tokenPromise: Promise<string> | null = null;

function csrfToken(refresh = false): Promise<string> {
  if (refresh) tokenPromise = null;
  tokenPromise ??= fetch("/api/whoami", { credentials: "include" })
    .then((r) => r.json())
    .then((j) => j?.data?.session?.csrf_token ?? "");
  return tokenPromise;
}

export async function api<T = any>(path: string, body?: unknown, method?: string): Promise<T> {
  const verb = method ?? (body === undefined ? "GET" : "POST");
  const send = async (refresh: boolean) => {
    const init: RequestInit = { credentials: "include", method: verb };
    if (verb !== "GET") {
      init.headers = { "Content-Type": "application/json", "X-CSRF-Token": await csrfToken(refresh) };
      init.body = JSON.stringify(body ?? {});
    }
    const res = await fetch(`/api/bench${path}`, init);
    return { res, json: await res.json().catch(() => null) };
  };

  let { res, json } = await send(false);
  // The session can be replaced under a page that stays open (it expires,
  // or the server's database changes); fetch its new token and try once more.
  if (res.status === 401 && String(json?.error ?? "").startsWith("csrf_")) {
    ({ res, json } = await send(true));
  }
  if (!res.ok || json?.error) {
    throw new Error(json?.message ?? json?.error ?? `${res.status} ${res.statusText}`);
  }
  return json?.data as T;
}

/** POSTs to /api/bench and returns the response body as a file. */
export async function apiBlob(path: string, body: unknown): Promise<Blob> {
  const send = async (refresh: boolean) =>
    fetch(`/api/bench${path}`, {
      credentials: "include",
      method: "POST",
      headers: { "Content-Type": "application/json", "X-CSRF-Token": await csrfToken(refresh) },
      body: JSON.stringify(body),
    });
  let res = await send(false);
  let failure = res.ok ? null : await res.json().catch(() => null);
  if (res.status === 401 && String(failure?.error ?? "").startsWith("csrf_")) {
    res = await send(true);
    failure = res.ok ? null : await res.json().catch(() => null);
  }
  if (!res.ok) throw new Error(failure?.message ?? failure?.error ?? `${res.status} ${res.statusText}`);
  return res.blob();
}

export function parseJson(text: string | null | undefined): any {
  if (!text) return null;
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

/** What a llama.cpp server said it was running, e.g. "IQ4_XS - 4.25 bpw". */
export function quantOf(session: any): string {
  const info = parseJson(session?.server_info);
  const model = info?.models?.data?.find((m: any) => m.id === session.model) ?? info?.models?.data?.[0];
  return model?.meta?.ftype ?? "";
}

/** The reasoning effort the session asked for, or "" for the server's default. */
export function effortOf(session: any): string {
  return parseJson(session?.params)?.reasoning_effort ?? "";
}

export const EFFORTS = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/** Whether the session was offered the edit_shader tool. */
export function editToolOf(session: any): boolean {
  return parseJson(session?.params)?.edit_tool === true;
}

export function contextOf(session: any): number | null {
  const info = parseJson(session?.server_info);
  return info?.props?.default_generation_settings?.n_ctx ?? info?.models?.data?.[0]?.meta?.n_ctx ?? null;
}

export function duration(ms: number | null | undefined): string {
  if (ms == null) return "";
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(1)} s`;
  const m = Math.floor(s / 60);
  return `${m} min ${Math.round(s - m * 60)} s`;
}

export function count(n: number | null | undefined): string {
  return n == null ? "" : n.toLocaleString("en-US");
}

export const STATUS_LABEL: Record<string, string> = {
  idle: "Idle",
  queued: "Queued",
  running: "Running",
  done: "Done",
  no_done: "Stopped without done",
  max_steps: "Hit step limit",
  timeout: "Timed out",
  error: "Error",
  cancelled: "Cancelled",
};

/** Tailwind classes for a status pill. */
export function statusClass(status: string): string {
  switch (status) {
    case "done":
      return "bg-emerald-500/15 text-emerald-300";
    case "running":
      return "bg-sky-500/15 text-sky-300";
    case "queued":
    case "idle":
      return "bg-muted text-muted-foreground";
    case "error":
      return "bg-red-500/15 text-red-300";
    default:
      return "bg-amber-500/15 text-amber-300";
  }
}
