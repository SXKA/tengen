import type { StoneColor } from "./components/Board";
import { RULES, type RuleId } from "./engine/protocol";
import { defaultLang, type Lang } from "./i18n";
import { ENGINES, type EngineId } from "./match/catalog";
import type { Side } from "./match/match";

/** Think times offered, in milliseconds. */
export const THINK_TIMES = [200, 500, 1000, 2000, 5000, 10000];

/** Think time and depth cap per strength level. */
export const LEVELS = [
  { ms: 400, depth: 3 },
  { ms: 700, depth: 0 },
  { ms: 2500, depth: 0 },
  { ms: 7000, depth: 0 },
];
export const SIZES = [15, 20];

export type Mode = "play" | "watch";

export interface Settings {
  mode: Mode;
  human: StoneColor;
  level: number;
  size: number;
  rule: RuleId;
  threats: boolean;
  /** Move numbers on the stones. */
  numbers: boolean;
  lang: Lang;
  /** Engine matches: who plays each side, for how long a move. */
  engines: Record<Side, EngineId>;
  ms: Record<Side, number>;
  randomOpening: boolean;
}

const STORAGE_KEY = "tengen.settings";

export function loadSettings(): Settings {
  const fallback: Settings = {
    mode: "play",
    human: "black",
    level: 1,
    size: 15,
    rule: "freestyle",
    threats: false,
    numbers: false,
    lang: defaultLang(),
    engines: { black: "tengen", white: "rapfi-classical" },
    ms: { black: 1000, white: 1000 },
    randomOpening: false,
  };
  try {
    const saved = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "{}") as Partial<Settings>;
    const settings = { ...fallback, ...saved };
    if (settings.lang !== "en" && settings.lang !== "zh") settings.lang = fallback.lang;
    if (!SIZES.includes(settings.size)) settings.size = fallback.size;
    if (!Number.isInteger(settings.level) || !LEVELS[settings.level]) settings.level = fallback.level;
    if (settings.human !== "white") settings.human = fallback.human;
    for (const key of ["threats", "numbers", "randomOpening"] as const)
      if (typeof settings[key] !== "boolean") settings[key] = fallback[key];
    if (!RULES.includes(settings.rule)) settings.rule = fallback.rule;
    if (settings.mode !== "watch") settings.mode = "play";
    const known = (id: unknown) => ENGINES.some((e) => e.id === id);
    settings.engines = {
      black: known(settings.engines?.black) ? settings.engines.black : fallback.engines.black,
      white: known(settings.engines?.white) ? settings.engines.white : fallback.engines.white,
    };
    const time = (ms: unknown, side: Side) => (THINK_TIMES.includes(ms as number) ? (ms as number) : fallback.ms[side]);
    settings.ms = { black: time(settings.ms?.black, "black"), white: time(settings.ms?.white, "white") };
    return settings;
  } catch {
    return fallback;
  }
}

export function saveSettings(settings: Settings) {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(settings));
  } catch {
    // Storage can be unavailable (private mode); settings then last for the visit.
  }
}
