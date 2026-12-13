import "@testing-library/jest-dom/vitest";
import { cleanup } from "@testing-library/react";
import { afterEach } from "vitest";

afterEach(() => {
  cleanup();
});

if (typeof Element !== "undefined" && !Element.prototype.scrollIntoView) {
  Element.prototype.scrollIntoView = () => {};
}

// jsdom defaults `document.hasFocus()` to `false`; default to a focused window like a real desktop tab
// while allowing individual tests to override `document.hasFocus` to test unfocused behavior.
if (typeof document !== "undefined") {
  document.hasFocus = () => true;
}
