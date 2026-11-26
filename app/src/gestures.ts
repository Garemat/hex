// Two-finger horizontal swipe → session switch.
//
// No webview exposes a real swipe gesture to pages: macOS, WebView2 and
// Wayland/WebKitGTK all deliver two-finger swipes as horizontal wheel
// events (GTK3 in many small deltas). So we accumulate horizontal deltas
// and fire once per gesture, swallowing the momentum tail.

export interface SwipeOptions {
  /** Accumulated px of horizontal travel needed to fire. */
  threshold: number;
  /** A gap this long (ms) between wheel events ends the gesture. */
  gestureGapMs: number;
}

const DEFAULTS: SwipeOptions = { threshold: 140, gestureGapMs: 200 };

export function installSwipe(
  target: HTMLElement,
  onSwipe: (direction: 1 | -1) => void,
  opts: Partial<SwipeOptions> = {},
): void {
  const { threshold, gestureGapMs } = { ...DEFAULTS, ...opts };
  let acc = 0;
  let last = 0;
  let fired = false;

  target.addEventListener(
    "wheel",
    (e) => {
      if (Math.abs(e.deltaX) <= Math.abs(e.deltaY)) return;
      // Horizontal-dominant: ours, not the terminal's.
      e.preventDefault();
      e.stopPropagation();

      const now = performance.now();
      if (now - last > gestureGapMs) {
        acc = 0;
        fired = false;
      }
      last = now;
      if (fired) return; // swallow the rest of this gesture, incl. momentum

      acc += e.deltaMode === WheelEvent.DOM_DELTA_LINE ? e.deltaX * 16 : e.deltaX;
      if (Math.abs(acc) >= threshold) {
        fired = true;
        onSwipe(acc > 0 ? 1 : -1);
      }
    },
    { passive: false, capture: true },
  );
}
