// Calls to /api/bench. Every response is the server's {data, error} envelope.

function csrfToken(): string {
  return document.body.dataset.csrf ?? "";
}

export async function api<T = any>(path: string, body?: unknown, method?: string): Promise<T> {
  const init: RequestInit = { credentials: "include", method: method ?? (body === undefined ? "GET" : "POST") };
  if (init.method !== "GET") {
    init.headers = { "Content-Type": "application/json", "X-CSRF-Token": csrfToken() };
    init.body = JSON.stringify(body ?? {});
  }
  const res = await fetch(`/api/bench${path}`, init);
  const json = await res.json().catch(() => null);
  if (!res.ok || json?.error) {
    throw new Error(json?.error ?? json?.message ?? `${res.status} ${res.statusText}`);
  }
  return json?.data as T;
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
