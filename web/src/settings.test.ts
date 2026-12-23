import { afterEach, expect, it, vi } from "vitest";
import { loadSettings } from "./settings";

afterEach(() => vi.unstubAllGlobals());

it("recovers invalid settings without losing valid preferences", () => {
  const saved = {
    lang: "fr",
    human: "red",
    level: -1,
    size: 42,
    rule: "renju",
    threats: "false",
    numbers: true,
    randomOpening: 1,
    engines: { black: "unknown", white: "pela" },
    ms: { black: 500, white: -200 },
  };
  vi.stubGlobal("navigator", { language: "zh-TW" });
  vi.stubGlobal("localStorage", { getItem: () => JSON.stringify(saved) });
  expect(loadSettings()).toEqual({
    mode: "play",
    lang: "zh",
    human: "black",
    level: 1,
    size: 15,
    rule: "renju",
    threats: false,
    numbers: true,
    randomOpening: false,
    engines: { black: "tengen", white: "pela" },
    ms: { black: 500, white: 1000 },
  });
});

it("can start a game even when stored data is truncated", () => {
  vi.stubGlobal("localStorage", { getItem: () => "{" });
  expect(loadSettings()).toMatchObject({ mode: "play", size: 15, rule: "freestyle" });
});
