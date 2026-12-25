/**
 * A tab opened before a deploy asks for chunks that are gone. Load the new page, once:
 * if that does not help, let the error show rather than reload for ever.
 */
export function reloadOnStaleChunk() {
  window.addEventListener("vite:preloadError", (event) => {
    if (Date.now() - Number(sessionStorage.getItem("reloadedAt")) < 60_000) return;
    sessionStorage.setItem("reloadedAt", String(Date.now()));
    event.preventDefault();
    window.location.reload();
  });
}
