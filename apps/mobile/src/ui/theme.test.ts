import { afterEach, describe, expect, it, vi } from "vitest";
import { blackColors, colors as darkColors } from "@muxflow/client-core";

import { colors, getActiveMobileTheme, setActiveMobileTheme, themedStyles } from "./theme";

afterEach(() => setActiveMobileTheme("dark"));

describe("mobile theme", () => {
  it("switches direct color reads without changing the default", () => {
    expect(getActiveMobileTheme()).toBe("dark");
    expect(colors.chromeBg).toBe(darkColors.chromeBg);
    setActiveMobileTheme("black");
    expect(colors.chromeBg).toBe(blackColors.chromeBg);
  });

  it("invalidates lazy styles when the theme changes", () => {
    const factory = vi.fn(() => ({ root: { backgroundColor: colors.chromeBg } }));
    const styles = themedStyles(factory);
    expect(styles.root.backgroundColor).toBe(darkColors.chromeBg);
    expect(styles.root.backgroundColor).toBe(darkColors.chromeBg);
    expect(factory).toHaveBeenCalledTimes(1);

    setActiveMobileTheme("black");
    expect(styles.root.backgroundColor).toBe(blackColors.chromeBg);
    expect(factory).toHaveBeenCalledTimes(2);
  });
});
