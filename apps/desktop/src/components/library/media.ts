/** Let go of a file shown in a `<video>` so Windows can rename or delete it. */
export function releaseVideo(v: HTMLVideoElement | null) {
  if (!v) return;
  v.pause();
  v.src = "";
  v.load();
}

/** Focus a clip card by id once React has rendered it. */
export function focusCard(id: number) {
  requestAnimationFrame(() => {
    const el = document.querySelector<HTMLElement>(`[data-clip-id="${id}"]`);
    if (el) { el.focus({ preventScroll: true }); el.scrollIntoView({ block: "nearest" }); }
  });
}
