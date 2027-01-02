import Svg, { Circle, G, Path } from "react-native-svg";

import { CLAUDE_ICON, CODEX_ICON, DSH_ICON, GENERIC_ICON, isClaudeAdapter, isCodexAdapter, isDshAdapter, isOpencodeAdapter, isPiAdapter, OPENCODE_ICON, PI_ICON, PIN_ICON } from "../agentIconPaths";

/**
 * The adapter marks, drawn from the desktop's geometry (`agentIconPaths.ts`,
 * pinned to `AgentIdentity.tsx` by a test). Claude's four strokes and Codex's
 * blossom are drawn to the same optical weight, not the same box: the blossom
 * fills its viewBox edge to edge, so the desktop insets it ~14% about its own
 * centre, and that transform comes along verbatim.
 */
export function AgentIcon({ adapterId, size, color }: { adapterId: string; size: number; color: string }) {
  if (isClaudeAdapter(adapterId)) {
    return (
      <Svg height={size} viewBox={CLAUDE_ICON.viewBox} width={size}>
        <Path d={CLAUDE_ICON.path} fill="none" stroke={color} strokeLinecap="round" strokeWidth={CLAUDE_ICON.strokeWidth} />
      </Svg>
    );
  }
  if (isCodexAdapter(adapterId)) {
    return (
      <Svg height={size} viewBox={CODEX_ICON.viewBox} width={size}>
        <G transform={CODEX_ICON.transform}>
          <Path d={CODEX_ICON.path} fill={color} />
        </G>
      </Svg>
    );
  }
  if (isPiAdapter(adapterId)) {
    return (
      <Svg height={size} viewBox={PI_ICON.viewBox} width={size}>
        <G transform={PI_ICON.transform}>
          <Path d={PI_ICON.path} fill={color} />
        </G>
      </Svg>
    );
  }
  if (isOpencodeAdapter(adapterId)) {
    return (
      <Svg height={size} viewBox={OPENCODE_ICON.viewBox} width={size}>
        <G transform={OPENCODE_ICON.transform}>
          <Path d={OPENCODE_ICON.frame} fill={color} />
          <Path d={OPENCODE_ICON.block} fill={color} opacity={OPENCODE_ICON.blockOpacity} />
        </G>
      </Svg>
    );
  }
  if (isDshAdapter(adapterId)) {
    return (
      <Svg height={size} viewBox={DSH_ICON.viewBox} width={size}>
        <Path d={DSH_ICON.path} fill={color} />
      </Svg>
    );
  }
  return (
    <Svg height={size} viewBox={GENERIC_ICON.viewBox} width={size}>
      <Circle {...GENERIC_ICON.face} fill="none" stroke={color} strokeWidth={GENERIC_ICON.strokeWidth} />
      {GENERIC_ICON.eyes.map((eye) => <Circle key={eye.cx} {...eye} fill={color} />)}
      <Path d={GENERIC_ICON.mouth} fill="none" stroke={color} strokeLinecap="round" strokeWidth={GENERIC_ICON.strokeWidth} />
    </Svg>
  );
}

/** The desktop `Icon` set's pin, beside a pinned row's name. `filled` fills its head: the pinned state of a pin toggle. */
export function PinIcon({ size, color, filled = false }: { size: number; color: string; filled?: boolean }) {
  return (
    <Svg height={size} viewBox={PIN_ICON.viewBox} width={size}>
      {PIN_ICON.paths.map((d, index) => <Path d={d} fill={filled && index === 0 ? color : "none"} key={d} stroke={color} strokeLinecap="round" strokeLinejoin="round" strokeWidth={PIN_ICON.strokeWidth} />)}
    </Svg>
  );
}
