// Keep candidate selection local to its own control. The confirming Enter
// can arrive after compositionend with both isComposing and 229 cleared.
export function protectComposition(node: HTMLElement) {
  const controller = new AbortController();
  const { signal } = controller;
  let composing = false;
  let ended: number | null = null;

  function clearEnd() {
    ended = null;
  }

  node.addEventListener("compositionstart", () => {
    composing = true;
    clearEnd();
  }, { signal });
  node.addEventListener("compositionend", event => {
    composing = false;
    ended = event.timeStamp;
  }, { signal });
  node.addEventListener("blur", () => {
    composing = false;
    clearEnd();
  }, { signal });
  node.addEventListener("keyup", clearEnd, { signal });
  node.addEventListener("pointerdown", clearEnd, { signal });
  node.addEventListener("keydown", event => {
    // A release, focus change or another keystroke ends the gesture. Bound
    // the interval too, since mouse selection can finish without a keyup.
    const confirming = ended !== null && event.key === "Enter" &&
      event.timeStamp >= ended && event.timeStamp - ended < 50;
    clearEnd();
    if (composing || event.isComposing || event.keyCode === 229) {
      // The IME still needs its native default action.
      event.stopPropagation();
    } else if (confirming) {
      event.stopPropagation();
      event.preventDefault();
    }
  }, { capture: true, signal });

  return { destroy: () => controller.abort() };
}
