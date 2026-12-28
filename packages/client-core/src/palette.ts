// Shared palette; desktop CSS is generated from this source. Layout stays platform-specific.
export const colors = {
  // ── Chrome surfaces ───────────────────────────────────────────────────
  chromeBg: "#282c34",
  chromeRaised: "#2c313a",
  chromeHairline: "#313640",
  chromeBorder: "#3e4451",
  chromeHover: "#2f343e",
  chromeSelected: "#353b45",
  // A selected row's edge. Dark fills a selected row a step lighter and needs no
  // edge, so it is the fill itself; light draws white rows that need one.
  chromeSelectedEdge: "#353b45",

  // ── Chrome ink ────────────────────────────────────────────────────────
  chromeInk: "#c4c8c6",
  chromeInkStrong: "#ffffff",
  // Raised from #8f96a1 and #636b78, which drew hints and labels at 2.4:1 on a
  // dialog. Faint stays a step below dim, so the two still read as two levels.
  chromeDim: "#a4abb6",
  chromeFaint: "#7f8794",

  // ── Accent and destructive ────────────────────────────────────────────
  accent: "#7aa6da",
  accentInk: "#282c34",
  accentWash: "rgba(122, 166, 218, 0.12)",
  // The accent as small text: a link. Its own role because light's accent is a
  // hair under 4.5:1 on the ground; dark's passes as it is.
  linkInk: "#7aa6da",
  danger: "#cc6566",
  dangerInk: "#e79596",
  dangerWash: "rgba(204, 101, 102, 0.13)",

  // ── Status ────────────────────────────────────────────────────────────
  ok: "#28c840",
  // Success and the working state as small text, where light's fills read at
  // 3.2 and 3.1:1 on the ground. Dark's pass as they are.
  okInk: "#28c840",
  workingInk: "#f0c674",
  warn: "#febc2e",

  // ── Elevation ─────────────────────────────────────────────────────────
  // Shadows and scrims mix this toward transparent at their own strength.
  shadow: "#000000",
} as const;

export const terminalTheme = {
  background: "#282c34",
  foreground: "#ffffff",
  cursor: "#ffffff",
  cursorAccent: "#353a44",
  selectionBackground: "#ffffff",
  selectionForeground: "#282c34",
  black: "#1d1f21",
  red: "#cc6566",
  green: "#b6bd68",
  yellow: "#f0c674",
  blue: "#82a2be",
  magenta: "#b294bb",
  cyan: "#8abeb7",
  white: "#c4c8c6",
  brightBlack: "#666666",
  brightRed: "#d54e53",
  brightGreen: "#b9ca4b",
  brightYellow: "#e7c547",
  brightBlue: "#7aa6da",
  brightMagenta: "#c397d8",
  brightCyan: "#70c0b1",
  brightWhite: "#eaeaea",
} as const;

export const stateColors = {
  working: terminalTheme.yellow,
  blocked: terminalTheme.red,
  done: terminalTheme.cyan,
  unknown: colors.chromeDim,
} as const;

// ── Light theme (desktop) ───────────────────────────────────────────────
// Neutral zinc greys rather than One Light's
// blue-tinted ones, the work area a shade whiter than the chrome around it,
// and white selected rows set off by a border.
export const lightColors = {
  chromeBg: "#fafafa",
  // Raised stays a grey a step below the ground, not white: borderless code
  // blocks, inline code and table stripes are drawn in it.
  chromeRaised: "#f4f4f5",
  chromeHairline: "#e4e4e7",
  chromeBorder: "#d4d4d8",
  chromeHover: "#ececee",
  // White with a border, so a selected row is a different shape from a hovered
  // one rather than a lighter shade of it.
  chromeSelected: "#ffffff",
  chromeSelectedEdge: "#d4d4d8",

  chromeInk: "#27272a",
  chromeInkStrong: "#18181b",
  chromeDim: "#71717b",
  // Darker than zinc's #9f9fa9, which drew section labels at 2.5:1.
  chromeFaint: "#85858e",

  accent: "#2f6fe0",
  accentInk: "#ffffff",
  accentWash: "rgba(47, 111, 224, 0.12)",
  linkInk: "#2563eb",
  danger: "#dc2626",
  dangerInk: "#b91c1c",
  dangerWash: "rgba(220, 38, 38, 0.13)",

  ok: "#16a34a",
  okInk: "#15803d",
  workingInk: "#b45309",
  warn: "#b45309",

  // Softer than black: a light surface needs a fraction of the dark lift.
  shadow: "#18181b40",
} as const satisfies Record<keyof typeof colors, string>;

// VS Code's light terminal colours, with every text
// colour at 4.5:1 or better on the background. VS Code leaves yellow and cyan
// near 3:1, and shell prompts are commonly drawn in cyan, so both are darkened
// here, as are the bright green, yellow and white CLIs print emphasis in;
// white (7) is a grey for the same reason.
export const lightTerminalTheme = {
  background: "#fcfcfc",
  foreground: "#1c2129",
  cursor: "#26384e",
  cursorAccent: "#fcfcfc",
  selectionBackground: "#253f6333",
  selectionForeground: "#1c2129",
  black: "#000000",
  red: "#cd3131",
  green: "#107c10",
  yellow: "#8f6a00",
  blue: "#0451a5",
  magenta: "#bc05bc",
  cyan: "#0e7490",
  white: "#555555",
  brightBlack: "#666666",
  brightRed: "#cd3131",
  brightGreen: "#0a7a0a",
  brightYellow: "#7a6400",
  brightBlue: "#0451a5",
  brightMagenta: "#bc05bc",
  brightCyan: "#0e7490",
  brightWhite: "#6e6e6e",
} as const satisfies Record<keyof typeof terminalTheme, string>;

export const lightStateColors = {
  working: "#d97706",
  blocked: lightColors.danger,
  done: lightTerminalTheme.cyan,
  unknown: lightColors.chromeDim,
} as const satisfies Record<keyof typeof stateColors, string>;

// A true-black alternative to the blue-grey dark theme. Surfaces stay black or
// very near black, and every border is a visible step above the black ground.
export const blackColors = {
  ...colors,
  chromeBg: "#000000",
  chromeRaised: "#0a0a0a",
  chromeHairline: "#1a1a1a",
  chromeBorder: "#262626",
  chromeHover: "#141414",
  chromeSelected: "#1f1f1f",
  chromeSelectedEdge: "#262626",
  accentInk: "#000000",
} as const satisfies Record<keyof typeof colors, string>;

export const blackTerminalTheme = {
  ...terminalTheme,
  background: "#000000",
  cursorAccent: "#262626",
  selectionForeground: "#000000",
  black: "#000000",
} as const satisfies Record<keyof typeof terminalTheme, string>;

export const blackStateColors = {
  ...stateColors,
  unknown: blackColors.chromeDim,
} as const satisfies Record<keyof typeof stateColors, string>;


export const terminalCssTokens: Record<keyof typeof terminalTheme, string> = {
  background: "--term-bg",
  foreground: "--term-fg",
  cursor: "--term-cursor",
  cursorAccent: "--term-cursor-text",
  selectionBackground: "--term-selection-bg",
  selectionForeground: "--term-selection-fg",
  black: "--term-0",
  red: "--term-1",
  green: "--term-2",
  yellow: "--term-3",
  blue: "--term-4",
  magenta: "--term-5",
  cyan: "--term-6",
  white: "--term-7",
  brightBlack: "--term-8",
  brightRed: "--term-9",
  brightGreen: "--term-10",
  brightYellow: "--term-11",
  brightBlue: "--term-12",
  brightMagenta: "--term-13",
  brightCyan: "--term-14",
  brightWhite: "--term-15",
};

