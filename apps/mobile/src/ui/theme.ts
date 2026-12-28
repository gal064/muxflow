import { createStore } from "zustand/vanilla";
import { useStore } from "zustand";
import {
  blackColors,
  blackStateColors,
  blackTerminalTheme,
  colors as darkColors,
  stateColors as darkStateColors,
  terminalTheme as darkTerminalTheme,
} from "@muxflow/client-core";

export type MobileTheme = "dark" | "black";

const palettes = {
  dark: { colors: darkColors, stateColors: darkStateColors, terminalTheme: darkTerminalTheme },
  black: { colors: blackColors, stateColors: blackStateColors, terminalTheme: blackTerminalTheme },
} as const;

const activeThemeStore = createStore<{ theme: MobileTheme }>(() => ({ theme: "dark" }));

/** Apply the persisted phone preference to the active UI palette. */
export function setActiveMobileTheme(theme: MobileTheme): void {
  activeThemeStore.setState({ theme });
}

export function getActiveMobileTheme(): MobileTheme {
  return activeThemeStore.getState().theme;
}

export function subscribeMobileTheme(listener: (theme: MobileTheme) => void): () => void {
  return activeThemeStore.subscribe((state, previous) => {
    if (state.theme !== previous.theme) listener(state.theme);
  });
}

/** Subscribe a rendered component so existing styles follow a theme change. */
export function useMobileTheme(): MobileTheme {
  return useStore(activeThemeStore, (state) => state.theme);
}

function activePalette<T extends "colors" | "stateColors" | "terminalTheme">(group: T) {
  return palettes[getActiveMobileTheme()][group];
}

/**
 * The mobile app has hundreds of static StyleSheet declarations. These proxies
 * keep their public token shape while reading the active palette when a screen
 * renders. The targets have the same keys in both palettes.
 */
export const colors: typeof darkColors = new Proxy(darkColors, {
  get(_target, property) {
    return Reflect.get(activePalette("colors"), property);
  },
});

export const stateColors: typeof darkStateColors = new Proxy(darkStateColors, {
  get(_target, property) {
    return Reflect.get(activePalette("stateColors"), property);
  },
});

export const terminalTheme: typeof darkTerminalTheme = new Proxy(darkTerminalTheme, {
  get(_target, property) {
    return Reflect.get(activePalette("terminalTheme"), property);
  },
});

/**
 * Defer a StyleSheet.create factory until a style is read. A theme change
 * invalidates the cached styles on the next read, so existing declarations can
 * follow the selected palette without remounting navigation or screen state.
 */
export function themedStyles<T extends object>(factory: () => T): T {
  let styles: T | undefined;
  let stylesTheme: MobileTheme | undefined;
  const current = (): T => {
    const theme = getActiveMobileTheme();
    if (!styles || stylesTheme !== theme) {
      styles = factory();
      stylesTheme = theme;
    }
    return styles;
  };
  return new Proxy({} as T, {
    get(_target, property) {
      return Reflect.get(current(), property);
    },
    ownKeys() {
      return Reflect.ownKeys(current());
    },
    getOwnPropertyDescriptor(_target, property) {
      return Reflect.getOwnPropertyDescriptor(current(), property);
    },
  });
}
