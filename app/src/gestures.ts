// Two-finger swipes.
//
// No webview exposes a real swipe gesture to pages: macOS, WebView2 and
// Wayland/WebKitGTK all deliver two-finger swipes as wheel events (GTK3 in
// many small deltas). So we accumulate deltas along one axis and fire once
// per gesture, swallowing the momentum tail.

export interface SwipeOptions {
  axis: "x" | "y";
  /** Accumulated px of travel needed to fire (read on each gesture). */
  threshold: number | (() => number);
  /** A gap this long (ms) between wheel events ends the gesture. */
  gestureGapMs: number;
  /** Only treat the event as a swipe when this says so (e.g. a modifier is held). */
  when: (e: WheelEvent) => boolean;
}

const DEFAULTS: SwipeOptions = { axis: "x", threshold: 140, gestureGapMs: 200, when: () => true };

export function installSwipe(
  target: HTMLElement,
  onSwipe: (direction: 1 | -1) => void,
  opts: Partial<SwipeOptions> = {},
): void {
  const { axis, threshold, gestureGapMs, when } = { ...DEFAULTS, ...opts };
  let acc = 0;
  let last = 0;
  let fired = false;

  target.addEventListener(
    "wheel",
    (e) => {
      const d = axis === "x" ? e.deltaX : e.deltaY;
      const other = axis === "x" ? e.deltaY : e.deltaX;
      // Must dominate the other axis; vertical without `when` is the terminal's scroll.
      if (Math.abs(d) <= Math.abs(other) || !when(e)) return;
      e.preventDefault();
      e.stopPropagation();

      const now = performance.now();
      if (now - last > gestureGapMs) {
        acc = 0;
        fired = false;
      }
      last = now;
      if (fired) return; // swallow the rest of this gesture, incl. momentum

      acc += e.deltaMode === WheelEvent.DOM_DELTA_LINE ? d * 16 : d;
      if (Math.abs(acc) >= (typeof threshold === "function" ? threshold() : threshold)) {
        fired = true;
        onSwipe(acc > 0 ? 1 : -1);
      }
    },
    { passive: false, capture: true },
  );
}
