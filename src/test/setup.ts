import "@testing-library/jest-dom/vitest";
import { afterEach } from "vitest";

// jsdom ships no `AnimationEvent`, and React decides at import time whether to
// register the animation listeners at all (it drops the unprefixed
// animationend/animationstart/animationiteration names when the interface is
// missing). Without the interface React silently never calls `onAnimationEnd`,
// so the panel/grid choreography that depends on a fold finishing could not be
// tested. Define it before React DOM is imported — the event listener lists are
// built once, at module load.
// Nothing below may import React (or @testing-library/react) before this.
class AnimationEventPolyfill extends Event {
  readonly animationName: string;
  readonly elapsedTime: number;
  readonly pseudoElement: string;
  constructor(
    type: string,
    init: { animationName?: string; elapsedTime?: number; pseudoElement?: string; bubbles?: boolean } = {}
  ) {
    super(type, init);
    this.animationName = init.animationName ?? "";
    this.elapsedTime = init.elapsedTime ?? 0;
    this.pseudoElement = init.pseudoElement ?? "";
  }
}
function defineAnimationEvent(target: object) {
  if (typeof (target as { AnimationEvent?: unknown }).AnimationEvent === "function") return;
  Object.defineProperty(target, "AnimationEvent", {
    value: AnimationEventPolyfill,
    configurable: true,
    writable: true,
  });
}
defineAnimationEvent(globalThis);
// The jsdom Window has its own prototype chain. Deducing that the unprefixed
// animation events exist, React asks the *style declaration* for the prefix
// (`"animation" in div.style`), and jsdom implements only `webkitAnimation*`
// — so it subscribes to `webkitAnimationEnd`, spelled in that casing. jsdom's
// CSSOM never dispatches it, which is why an animation the DOM can see ends
// with no callback at all. Real animations report through both spellings
// (WebKit fires the standard `animationend` too), so tests dispatch the
// standard name and this alias carries it to the listener React registered.
if (typeof window !== "undefined") defineAnimationEvent(window);

import { cleanup } from "@testing-library/react";
import { applyLanguageChoice } from "../lib/i18n";

// Node 26+ ships experimental `localStorage`/`sessionStorage` globals that are
// `undefined` unless the process runs with `--localstorage-file`. Vitest's jsdom
// environment keeps globals that already exist on `globalThis`, so Node's value
// shadows jsdom's Storage and every test that touches it fails. Point the
// globals back at the jsdom window's real Storage.
const jsdomWindow = (globalThis as typeof globalThis & { jsdom?: { window: Window } }).jsdom?.window;
if (jsdomWindow) {
  for (const key of ["localStorage", "sessionStorage"] as const) {
    Object.defineProperty(globalThis, key, {
      value: jsdomWindow[key],
      configurable: true,
      writable: true,
    });
  }
}

/**
 * React only registers `onAnimationEnd` for `webkitAnimationEnd` here (see the
 * note above), and jsdom's CSSOM never dispatches that name — so an animation
 * the DOM can see ends with no callback at all. Real WebKit reports both
 * spellings, so tests firing the standard `animationend` are asking for what a
 * browser reports. This helper is the one way to say that:
 *
 *   fireAnimationEnd(element, "cardExpandOut")
 *
 * It delivers the aliased event the listener is registered for, with the
 * standard name so handlers read `animationName` the usual way. Only the test
 * rig needs this; the app itself reacts to the browser's own events.
 */
export function fireAnimationEnd(target: Element, animationName: string) {
  target.dispatchEvent(new window.AnimationEvent("webkitAnimationEnd", { bubbles: true, animationName }));
}

afterEach(() => {
  cleanup();
  // Tests assert on English literals; always leave the catalogue in English.
  applyLanguageChoice("en");
  if (typeof localStorage !== "undefined" && typeof localStorage.clear === "function")
    localStorage.clear();
});
