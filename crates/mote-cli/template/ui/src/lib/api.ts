export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
  ) {
    super(code);
  }
}

/** The one way the UI talks to the server: relative paths, JSON, failures as ApiError. */
export async function api<T>(path: `/api/${string}`, method = "GET", body?: unknown): Promise<T> {
  const reply = await fetch(path, { method, body: body === undefined ? undefined : JSON.stringify(body) });
  if (!reply.ok) {
    const failed = (await reply.json().catch(() => ({}))) as { error?: string };
    throw new ApiError(reply.status, failed.error ?? reply.statusText);
  }
  return (await reply.json()) as T;
}
