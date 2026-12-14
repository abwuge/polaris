// A subscription can stay mounted while a tab is in the background, while
// reading older messages or behind a mobile drawer. Acknowledge only a
// painted part of the result that the reader can actually see.
export function observeRead(target: Element, mark: () => void): () => void {
  let frame = 0;
  const scroller = target.closest(".chat-stream");
  function check(): void {
    frame = 0;
    if (!target.isConnected || document.visibilityState !== "visible" || !document.hasFocus()) return;
    const box = target.getBoundingClientRect();
    const clip = scroller?.getBoundingClientRect();
    const left = Math.max(0, box.left, clip?.left ?? 0);
    const top = Math.max(0, box.top, clip?.top ?? 0);
    const right = Math.min(innerWidth, box.right, clip?.right ?? innerWidth);
    const bottom = Math.min(innerHeight, box.bottom, clip?.bottom ?? innerHeight);
    // Crossing the viewport edge by one pixel is not a visible line of text.
    const style = getComputedStyle(target);
    const line = parseFloat(style.lineHeight) || parseFloat(style.fontSize);
    if (right <= left || bottom - top < Math.min(box.height, line)) return;
    const hit = document.elementFromPoint((left + right) / 2, (top + bottom) / 2);
    if (target.contains(hit)) mark();
  }
  function schedule(): void {
    if (!controller.signal.aborted && !frame) frame = requestAnimationFrame(check);
  }
  const observer = new IntersectionObserver(schedule);
  observer.observe(target);
  const controller = new AbortController();
  const options = { signal: controller.signal };
  window.addEventListener("focus", schedule, options);
  window.addEventListener("resize", schedule, options);
  document.addEventListener("visibilitychange", schedule, options);
  // A drawer or dialog can disappear without changing the target's bounds.
  document.addEventListener("click", schedule, options);
  document.addEventListener("keydown", schedule, options);
  document.addEventListener("transitionend", schedule, options);
  scroller?.addEventListener("scroll", schedule, options);
  return () => {
    observer.disconnect();
    controller.abort();
    cancelAnimationFrame(frame);
  };
}
