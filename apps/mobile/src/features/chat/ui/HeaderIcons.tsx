import Svg, { Circle, Path, Rect } from "react-native-svg";

// The marks of the chat's header and its Details sheet
// (mobile-chat-mock.html, S8), stroked on a 24-unit grid like the ones in
// ui/components/MediaIcons.tsx.

interface IconProps {
  size?: number;
  color: string;
}

/** Every shape here is an outline of the same weight. */
function outline(color: string) {
  return { fill: "none", stroke: color, strokeLinecap: "round", strokeLinejoin: "round", strokeWidth: "1.8" } as const;
}

/** A keyboard: voice mode's way back to the reply field. */
export function KeyboardIcon({ size = 18, color }: IconProps) {
  const line = outline(color);
  return (
    <Svg height={size} viewBox="0 0 24 24" width={size}>
      <Rect height="12" rx="2" width="19" x="2.5" y="6" {...line} />
      <Path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10" {...line} />
    </Svg>
  );
}

/** Four corners pointing out: voice mode's talk pane takes the whole screen. */
export function FullScreenIcon({ size = 18, color }: IconProps) {
  return (
    <Svg height={size} viewBox="0 0 24 24" width={size}>
      <Path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5" {...outline(color)} />
    </Svg>
  );
}

/** Four corners pointing in: the full-screen talk pane goes back to its place. */
export function MinimizeIcon({ size = 18, color }: IconProps) {
  return (
    <Svg height={size} viewBox="0 0 24 24" width={size}>
      <Path d="M9 4v5H4M15 4v5h5M9 20v-5H4M15 20v-5h5" {...outline(color)} />
    </Svg>
  );
}

/** Three dots: Details, with the agent's Snooze and Close. */
export function MoreIcon({ size = 20, color }: IconProps) {
  return (
    <Svg height={size} viewBox="0 0 24 24" width={size}>
      <Circle cx="5" cy="12" fill={color} r="1.8" />
      <Circle cx="12" cy="12" fill={color} r="1.8" />
      <Circle cx="19" cy="12" fill={color} r="1.8" />
    </Svg>
  );
}

/** A screen on its stand: the host. */
export function HostIcon({ size = 14, color }: IconProps) {
  const line = outline(color);
  return (
    <Svg height={size} viewBox="0 0 24 24" width={size}>
      <Rect height="12" rx="2" width="18" x="3" y="5" {...line} />
      <Path d="M8 21h8M12 17v4" {...line} />
    </Svg>
  );
}

/** A Git branch. */
export function BranchIcon({ size = 14, color }: IconProps) {
  const line = outline(color);
  return (
    <Svg height={size} viewBox="0 0 24 24" width={size}>
      <Circle cx="6" cy="5" r="2.2" {...line} />
      <Circle cx="6" cy="19" r="2.2" {...line} />
      <Circle cx="18" cy="8" r="2.2" {...line} />
      <Path d="M6 7.2v9.6M18 10.2c0 4-6 3-12 6" {...line} />
    </Svg>
  );
}
