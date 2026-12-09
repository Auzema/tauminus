// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The one module that imports the icon package. Everything else imports an
// icon from here, so swapping the package or its weight touches this file
// only. oxlint (no-restricted-imports) and primitives-rules.test.ts both
// enforce it. Icons are decorative: the control that holds one carries the
// accessible name.

import {
  AppWindow as PhAppWindow,
  ArrowCounterClockwise as PhArrowCounterClockwise,
  ArrowClockwise as PhArrowClockwise,
  ArrowLeft as PhArrowLeft,
  ArrowUp as PhArrowUp,
  ArrowsIn as PhArrowsIn,
  ArrowsOut as PhArrowsOut,
  ArrowsInLineVertical as PhArrowsInLineVertical,
  ArrowsOutLineVertical as PhArrowsOutLineVertical,
  ArrowsClockwise as PhArrowsClockwise,
  CaretDown as PhCaretDown,
  CaretRight as PhCaretRight,
  ChatCircleDots as PhChatCircleDots,
  Check as PhCheck,
  CheckCircle as PhCheckCircle,
  Circle as PhCircle,
  ClockCounterClockwise as PhClockCounterClockwise,
  Columns as PhColumns,
  Copy as PhCopy,
  Crosshair as PhCrosshair,
  Cube as PhCube,
  DotsThree as PhDotsThree,
  DownloadSimple as PhDownloadSimple,
  Eye as PhEye,
  EyeSlash as PhEyeSlash,
  File as PhFile,
  Folder as PhFolder,
  FolderOpen as PhFolderOpen,
  FolderPlus as PhFolderPlus,
  GearSix as PhGearSix,
  GitBranch as PhGitBranch,
  Globe as PhGlobe,
  GlobeSimple as PhGlobeSimple,
  HardDrives as PhHardDrives,
  Info as PhInfo,
  Layout as PhLayout,
  LockKey as PhLockKey,
  LinuxLogo as PhLinuxLogo,
  MagnifyingGlass as PhMagnifyingGlass,
  Minus as PhMinus,
  MinusCircle as PhMinusCircle,
  Pause as PhPause,
  Pencil as PhPencil,
  Plug as PhPlug,
  Plus as PhPlus,
  Power as PhPower,
  Prohibit as PhProhibit,
  Robot as PhRobot,
  SealQuestion as PhSealQuestion,
  ShareNetwork as PhShareNetwork,
  SidebarSimple as PhSidebarSimple,
  Spinner as PhSpinner,
  Square as PhSquare,
  Stack as PhStack,
  Terminal as PhTerminal,
  Trash as PhTrash,
  UserCircleDashed as PhUserCircleDashed,
  Warning as PhWarning,
  WarningCircle as PhWarningCircle,
  WifiSlash as PhWifiSlash,
  X as PhX,
  XCircle as PhXCircle,
  type Icon as PhosphorIcon,
  type IconProps,
} from "@phosphor-icons/react";

export type { IconProps };

/** Every icon is 16 px, regular weight and hidden from assistive technology unless a caller says otherwise. */
function adapt(Glyph: PhosphorIcon): (props: IconProps) => React.JSX.Element {
  return function Adapted(props: IconProps) {
    return <Glyph size={16} weight="regular" aria-hidden {...props} />;
  };
}

export const ArrowLeft = adapt(PhArrowLeft);
export const Refresh = adapt(PhArrowsClockwise);
export const Undo = adapt(PhArrowCounterClockwise);
export const AppMark = adapt(PhAppWindow);
export const ChevronDown = adapt(PhCaretDown);
export const ChevronRight = adapt(PhCaretRight);
export const Check = adapt(PhCheck);
export const CheckCircle = adapt(PhCheckCircle);
export const Copy = adapt(PhCopy);
export const Download = adapt(PhDownloadSimple);
export const More = adapt(PhDotsThree);
export const Info = adapt(PhInfo);
export const Minus = adapt(PhMinus);
export const Pencil = adapt(PhPencil);
export const Plus = adapt(PhPlus);
export const Trash = adapt(PhTrash);
export const Warning = adapt(PhWarning);
export const WarningCircle = adapt(PhWarningCircle);
export const Close = adapt(PhX);
export const Maximize = adapt(PhArrowsOut);
export const Square = adapt(PhSquare);
export const Restore = adapt(PhArrowsIn);
export const Share = adapt(PhShareNetwork);
export const SplitPane = adapt(PhColumns);
/** Activity marks: each has its own shape, so none is told apart by color alone. */
export const Dot = adapt(PhCircle);
export const AsksInput = adapt(PhChatCircleDots);
/** Agent status marks: one distinct shape per status word (9.2-R5). */
export const Failed = adapt(PhXCircle);
export const Interrupted = adapt(PhPause);
export const Starting = adapt(PhArrowClockwise);
export const Working = adapt(PhSpinner);
export const Cancelled = adapt(PhProhibit);
export const NoResult = adapt(PhMinusCircle);
export const Unconfirmed = adapt(PhSealQuestion);
export const Unknown = adapt(PhUserCircleDashed);
export const Search = adapt(PhMagnifyingGlass);
export const Settings = adapt(PhGearSix);
export const Power = adapt(PhPower);
export const StartScreen = adapt(PhLayout);
export const TerminalMark = adapt(PhTerminal);
/** A coding agent, as the launcher lists one. */
export const AgentMark = adapt(PhRobot);
/** A web page, as the launcher's Web preview. */
export const WebPage = adapt(PhGlobe);
/** Hidden files shown, and hidden, as the Files tab's toggle. */
export const Eye = adapt(PhEye);
export const EyeOff = adapt(PhEyeSlash);
/** The Git branch a project folder is on. */
export const GitBranch = adapt(PhGitBranch);
export const CollapseAll = adapt(PhArrowsInLineVertical);
export const ExpandAll = adapt(PhArrowsOutLineVertical);
export const Reveal = adapt(PhCrosshair);
export const File = adapt(PhFile);
export const Folder = adapt(PhFolder);
export const FolderPlus = adapt(PhFolderPlus);
export const FolderOpen = adapt(PhFolderOpen);
/** A workspace saved earlier, as Restore session. */
export const History = adapt(PhClockCounterClockwise);
/** Up one folder, in the folder browser. */
export const ArrowUp = adapt(PhArrowUp);
/** A folder that cannot be opened. */
export const Locked = adapt(PhLockKey);
/** A host that could not be reached. */
export const Offline = adapt(PhWifiSlash);
/** A saved host whose system is not known yet. */
export const Server = adapt(PhHardDrives);
/** Tabs that hold tmux panes. */
export const Layers = adapt(PhStack);
/** A serial port, as a tab's origin. */
export const SerialMark = adapt(PhPlug);
/** A connection to another machine, as a tab's origin. */
export const RemoteMark = adapt(PhGlobeSimple);
/** A project that came from Herdr. */
export const HerdrMark = adapt(PhCube);
/** This computer on Linux: no distribution is known, so no vendor mark (design/brand.ts). */
export const LinuxMark = adapt(PhLinuxLogo);
/** A panel on the left edge; mirrored for the Inspector on the right. */
export const PanelLeft = adapt(PhSidebarSimple);
export function PanelRight(props: IconProps) {
  return <PanelLeft mirrored {...props} />;
}
