// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The one module that imports the icon package. Everything else imports an
// icon from here, so swapping the package or its weight touches this file
// only. oxlint (no-restricted-imports) and primitives-rules.test.ts both
// enforce it. Icons are decorative: the control that holds one carries the
// accessible name.

import {
  AppWindow as PhAppWindow,
  FunnelSimple as PhFunnelSimple,
  Star as PhStar,
  Equals as PhEquals,
  GitDiff as PhGitDiff,
  TreeView as PhTreeView,
  ArrowCounterClockwise as PhArrowCounterClockwise,
  ArrowClockwise as PhArrowClockwise,
  ArrowLeft as PhArrowLeft,
  ArrowUp as PhArrowUp,
  ArrowUpRight as PhArrowUpRight,
  ArrowsIn as PhArrowsIn,
  ArrowsOut as PhArrowsOut,
  ArrowsInLineVertical as PhArrowsInLineVertical,
  ArrowsOutLineVertical as PhArrowsOutLineVertical,
  ArrowsClockwise as PhArrowsClockwise,
  ArrowDown as PhArrowDown,
  ArrowRight as PhArrowRight,
  CaretDown as PhCaretDown,
  CaretRight as PhCaretRight,
  ChatCircleDots as PhChatCircleDots,
  Check as PhCheck,
  CheckCircle as PhCheckCircle,
  Circle as PhCircle,
  CircleDashed as PhCircleDashed,
  ClockCounterClockwise as PhClockCounterClockwise,
  Columns as PhColumns,
  Wrench as PhWrench,
  Command as PhCommand,
  Copy as PhCopy,
  Play as PhPlay,
  Stop as PhStop,
  Crosshair as PhCrosshair,
  Cube as PhCube,
  DotsThree as PhDotsThree,
  DotsThreeVertical as PhDotsThreeVertical,
  TerminalWindow as PhTerminalWindow,
  DownloadSimple as PhDownloadSimple,
  Eye as PhEye,
  EyeSlash as PhEyeSlash,
  File as PhFile,
  FileCode as PhFileCode,
  FileLock as PhFileLock,
  FileText as PhFileText,
  FileZip as PhFileZip,
  Folder as PhFolder,
  FolderOpen as PhFolderOpen,
  FolderPlus as PhFolderPlus,
  GearSix as PhGearSix,
  SlidersHorizontal as PhSlidersHorizontal,
  GitBranch as PhGitBranch,
  GitPullRequest as PhGitPullRequest,
  XSquare as PhXSquare,
  SelectionSlash as PhSelectionSlash,
  ArrowLineLeft as PhArrowLineLeft,
  ArrowLineRight as PhArrowLineRight,
  Rows as PhRows,
  Record as PhRecord,
  ListBullets as PhListBullets,
  UploadSimple as PhUploadSimple,
  CloudArrowUp as PhCloudArrowUp,
  Link as PhLink,
  Globe as PhGlobe,
  GlobeSimple as PhGlobeSimple,
  HardDrives as PhHardDrives,
  Key as PhKey,
  Square as PhSquare,
  Scroll as PhScroll,
  TreeStructure as PhTreeStructure,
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
  Stack as PhStack,
  Terminal as PhTerminal,
  Trash as PhTrash,
  User as PhUser,
  Bell as PhBell,
  Keyboard as PhKeyboard,
  Palette as PhPalette,
  UserCircleDashed as PhUserCircleDashed,
  Warning as PhWarning,
  WarningCircle as PhWarningCircle,
  WifiSlash as PhWifiSlash,
  X as PhX,
  XCircle as PhXCircle,
  Code as PhCode,
  ArrowUDownLeft as PhArrowUDownLeft,
  PaperPlaneTilt as PhPaperPlaneTilt,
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
export const ArrowRight = adapt(PhArrowRight);
export const ArrowDown = adapt(PhArrowDown);
export const Refresh = adapt(PhArrowsClockwise);
export const Undo = adapt(PhArrowCounterClockwise);
export const AppMark = adapt(PhAppWindow);
export const Funnel = adapt(PhFunnelSimple);
export const Star = adapt(PhStar);
export const Equalize = adapt(PhEquals);
/** The pane layout button: a window with its panes. */
export const PaneLayout = adapt(PhLayout);
export const ChevronDown = adapt(PhCaretDown);
export const ChevronRight = adapt(PhCaretRight);
export const Check = adapt(PhCheck);
export const CheckCircle = adapt(PhCheckCircle);
/** A dependency that is not installed, or not known yet. */
export const NotInstalled = adapt(PhCircleDashed);
/** A newer version is available. */
export const UpdateAvailable = adapt(PhArrowUpRight);
export const CommandKey = adapt(PhCommand);
export const Copy = adapt(PhCopy);
export const Play = adapt(PhPlay);
export const Stop = adapt(PhStop);
export const Download = adapt(PhDownloadSimple);
export const More = adapt(PhDotsThree);
export const MoreVertical = adapt(PhDotsThreeVertical);
export const Info = adapt(PhInfo);
export const Minus = adapt(PhMinus);
export const Pencil = adapt(PhPencil);
export const Plus = adapt(PhPlus);
export const Trash = adapt(PhTrash);
export const Warning = adapt(PhWarning);
export const WarningCircle = adapt(PhWarningCircle);
export const Close = adapt(PhX);
export const Maximize = adapt(PhArrowsOut);
export const Restore = adapt(PhArrowsIn);
export const Share = adapt(PhShareNetwork);
export const SplitPane = adapt(PhColumns);
/** The editor's source view, its soft wrap, and sending a path to an agent. */
export const SourceView = adapt(PhCode);
export const WrapLines = adapt(PhArrowUDownLeft);
export const SendTo = adapt(PhPaperPlaneTilt);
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
/** A person: the account a host signs in as. */
export const UserMark = adapt(PhUser);
/** Settings groups: how the app looks, what notifies, the keyboard. */
export const PaletteMark = adapt(PhPalette);
export const BellMark = adapt(PhBell);
export const KeyboardMark = adapt(PhKeyboard);
export const Search = adapt(PhMagnifyingGlass);
export const Settings = adapt(PhGearSix);
/** The app's own Settings in the sidebar and rail, as the reference draws it. */
export const Preferences = adapt(PhSlidersHorizontal);
export const Power = adapt(PhPower);
export const StartScreen = adapt(PhLayout);
export const TerminalMark = adapt(PhTerminal);
/** A terminal tab: the window outline, as tabs and tree rows show it. */
export const TerminalTab = adapt(PhTerminalWindow);
/** A coding agent, as the launcher lists one. */
export const AgentMark = adapt(PhRobot);
/** A web page, as the launcher's Web preview. */
export const WebPage = adapt(PhGlobe);
/** Hidden files shown, and hidden, as the Files tab's toggle. */
export const Eye = adapt(PhEye);
export const EyeOff = adapt(PhEyeSlash);
/** The Git branch a project folder is on. */
export const GitBranch = adapt(PhGitBranch);
/** A project's Git changes, as the reference marks them. */
export const GitChanges = adapt(PhGitPullRequest);
/** Tab menu marks, so every item of the reference's tab menu has one. */
export const CloseAll = adapt(PhXSquare);
export const CloseOthers = adapt(PhSelectionSlash);
export const CloseLeft = adapt(PhArrowLineLeft);
export const CloseRight = adapt(PhArrowLineRight);
export const SplitDown = adapt(PhRows);
export const RecordMark = adapt(PhRecord);
export const CapturesMark = adapt(PhListBullets);
export const Upload = adapt(PhUploadSimple);
export const SyncMark = adapt(PhCloudArrowUp);
/** A live connection, as the status bar marks the focused pane's host. */
export const Connected = adapt(PhLink);
export const CollapseAll = adapt(PhArrowsInLineVertical);
export const ExpandAll = adapt(PhArrowsOutLineVertical);
export const Reveal = adapt(PhCrosshair);
export const File = adapt(PhFile);
export const FileCode = adapt(PhFileCode);
export const FileLock = adapt(PhFileLock);
export const FileText = adapt(PhFileText);
export const FileZip = adapt(PhFileZip);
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
export const Wrench = adapt(PhWrench);
/** Host tools sections: Keys & vaults, Tunnels and Terminal tools. */
/** The window's Maximize, a square as on Windows; Restore down draws two (`Copy`, mirrored). */
export const WindowMaximize = adapt(PhSquare);
export const KeyMark = adapt(PhKey);
export const TunnelMark = adapt(PhTreeStructure);
export const ScrollMark = adapt(PhScroll);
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
/** Show diff, in the Changes toolbar. */
export const ShowDiff = adapt(PhGitDiff);
/** Group by directory, in the Changes toolbar. */
export const GroupByFolder = adapt(PhTreeView);
