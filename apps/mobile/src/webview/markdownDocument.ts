import type { MobileTheme } from "../ui/theme";
import { MARKDOWN_HTML } from "./markdownBundle";

/** Put the active palette in the first paint, without replacing the WebView source later. */
export function markdownDocument(theme: MobileTheme): string {
  return MARKDOWN_HTML.replace('data-theme="dark"', `data-theme="${theme}"`);
}
