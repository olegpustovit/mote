import { useEffect, useRef, useState } from "react";

type State =
  | { step: "idle" }
  | { step: "sending"; percent: number }
  | { step: "storing" }
  | { step: "done"; id: string }
  | { step: "failed"; why: string };

const WHY: Record<number, string> = {
  408: "The connection is too slow.",
  413: "The file is too large.",
  503: "Too many uploads at the moment. Try again in a minute.",
  507: "There is no room for this file.",
};

/** One file as the raw request body. `fetch` cannot report how much was sent, so this is an XMLHttpRequest. */
function send(file: File, onState: (state: State) => void): () => void {
  const request = new XMLHttpRequest();
  request.open("POST", "/api/files");
  request.setRequestHeader("content-type", "application/octet-stream");
  request.setRequestHeader("x-file-name", encodeURIComponent(file.name));
  request.upload.onprogress = (e) => onState({ step: "sending", percent: Math.floor((100 * e.loaded) / Math.max(e.total, 1)) });
  // All sent. The server still writes it to the disk, and a buffering proxy only now begins to pass it on.
  request.upload.onload = () => onState({ step: "storing" });
  request.onload = () =>
    onState(request.status === 201 ? { step: "done", id: request.responseText } : { step: "failed", why: WHY[request.status] ?? "The upload failed." });
  request.onerror = () => onState({ step: "failed", why: "The connection was lost." });
  request.onabort = () => onState({ step: "idle" });
  request.send(file);
  return () => request.abort();
}

export function Upload({ onDone }: { onDone?: (id: string) => void }) {
  const [state, setState] = useState<State>({ step: "idle" });
  const cancel = useRef<(() => void) | null>(null);
  // Leaving the page stops the upload.
  useEffect(() => () => cancel.current?.(), []);
  const busy = state.step === "sending" || state.step === "storing";

  function choose(file: File | undefined) {
    if (!file) return;
    setState({ step: "sending", percent: 0 });
    cancel.current = send(file, (next) => {
      setState(next);
      if (next.step === "done") onDone?.(next.id);
    });
  }

  return (
    <div>
      <input
        type="file"
        aria-label="File"
        disabled={busy}
        onChange={(e) => {
          choose(e.target.files?.[0]);
          e.target.value = ""; // so that the same file can be chosen again
        }}
      />
      {state.step === "sending" && <progress aria-label="Sent" max={100} value={state.percent} />}
      {state.step === "storing" && <span role="status">Storing…</span>}
      {busy && <button onClick={() => cancel.current?.()}>Cancel</button>}
      {state.step === "done" && <a href={`/api/files/${state.id}`}>Download</a>}
      {state.step === "failed" && <p role="alert">{state.why}</p>}
    </div>
  );
}
