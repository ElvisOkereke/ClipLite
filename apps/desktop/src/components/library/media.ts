/** Let go of a file shown in a `<video>` so Windows can rename or delete it. */
export function releaseVideo(v: HTMLVideoElement | null) {
  if (!v) return;
  v.pause();
  v.src = "";
  v.load();
}

/** Focus a clip card by id once React has rendered it. With `onlyIfIdle`,
 *  only when nothing else has focus (the user hasn't moved on to the search
 *  box, a tag or another card meanwhile). */
export function focusCard(id: number, onlyIfIdle = false) {
  requestAnimationFrame(() => {
    const active = document.activeElement;
    if (onlyIfIdle && active && active !== document.body) return;
    const el = document.querySelector<HTMLElement>(`[data-clip-id="${id}"]`);
    if (el) { el.focus({ preventScroll: true }); el.scrollIntoView({ block: "nearest" }); }
  });
}
