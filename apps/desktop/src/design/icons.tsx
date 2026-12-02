// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The one module that imports the icon package. Everything else imports an
// icon from here, so swapping the package or its weight touches this file
// only. oxlint (no-restricted-imports) and primitives-rules.test.ts both
// enforce it. Icons are decorative: the control that holds one carries the
// accessible name.

import {
  ArrowLeft as PhArrowLeft,
  ArrowsClockwise as PhArrowsClockwise,
  CaretDown as PhCaretDown,
  CaretRight as PhCaretRight,
  Check as PhCheck,
  CheckCircle as PhCheckCircle,
  Copy as PhCopy,
  DotsThree as PhDotsThree,
  GearSix as PhGearSix,
  Info as PhInfo,
  Layout as PhLayout,
  MagnifyingGlass as PhMagnifyingGlass,
  Minus as PhMinus,
  Pencil as PhPencil,
  Plus as PhPlus,
  Power as PhPower,
  SidebarSimple as PhSidebarSimple,
  Terminal as PhTerminal,
  Trash as PhTrash,
  Warning as PhWarning,
  WarningCircle as PhWarningCircle,
  X as PhX,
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
export const ChevronDown = adapt(PhCaretDown);
export const ChevronRight = adapt(PhCaretRight);
export const Check = adapt(PhCheck);
export const CheckCircle = adapt(PhCheckCircle);
export const Copy = adapt(PhCopy);
export const More = adapt(PhDotsThree);
export const Info = adapt(PhInfo);
export const Minus = adapt(PhMinus);
export const Pencil = adapt(PhPencil);
export const Plus = adapt(PhPlus);
export const Trash = adapt(PhTrash);
export const Warning = adapt(PhWarning);
export const WarningCircle = adapt(PhWarningCircle);
export const Close = adapt(PhX);
export const Search = adapt(PhMagnifyingGlass);
export const Settings = adapt(PhGearSix);
export const Power = adapt(PhPower);
export const StartScreen = adapt(PhLayout);
export const TerminalMark = adapt(PhTerminal);
/** A panel on the left edge; mirrored for the Inspector on the right. */
export const PanelLeft = adapt(PhSidebarSimple);
export function PanelRight(props: IconProps) {
  return <PanelLeft mirrored {...props} />;
}
