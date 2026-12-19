// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ReactNode } from "react";
import { useUiText } from "@/design/language.ts";
import { ArrowLeft, Plus } from "@/design/icons.tsx";
import type { AgentGroupRows } from "@/features/agents/agents-list.ts";
import type { MainScreen, SubScreen } from "./phone-routes.ts";
import "./phone-header.css";

const parentOf = {
  "New tab": "Terminal",
  Tabs: "Terminal",
  Compose: "Terminal",
  "Needs input": "Agents",
  "Host settings": "Hosts",
  Files: "More",
  Changes: "More",
  Ports: "More",
  Transfers: "More",
  Preview: "More",
  "Host tools": "More",
  Settings: "More",
  "Session sharing": "More",
  Start: "More",
} as const satisfies Record<SubScreen, MainScreen>;

type ListHeaderProps =
  | { screen: "Agents"; groups: readonly AgentGroupRows[] | undefined }
  | { screen: "Hosts"; hosts: number | undefined; connected: number | undefined; onAdd: () => void }
  | { screen: "More" };

type HeaderProps =
  | {
      screen: "Terminal";
      title: string;
      trailing?: ReactNode;
    }
  | ListHeaderProps
  | {
      screen: SubScreen;
      onBack: (parent: MainScreen) => void;
      backLabel?: string;
      title?: string;
      trailing?: ReactNode;
    };

function AgentSummary({ groups }: { groups: readonly AgentGroupRows[] }) {
  const attention = groups.find((group) => group.id === "attention")?.rows.length ?? 0;
  const running = groups.find((group) => group.id === "progress")?.rows.length ?? 0;
  return (
    <>
      {attention > 0 && <span className="tm-phone-chip attention">{attention} need attention</span>}
      {running > 0 && <span className="tm-phone-chip running">{running} running</span>}
      <span className="tm-phone-chip">all hosts</span>
    </>
  );
}

/** Content of the phone frame's header landmark. */
export function PhoneHeader(props: HeaderProps) {
  const t = useUiText();
  if (props.screen === "Terminal") {
    return (
      <div className="tm-screen-head terminal">
        <div className="tm-screen-context">
          <h1>{props.title}</h1>
        </div>
        {props.trailing}
      </div>
    );
  }
  if ("onBack" in props) {
    const parent = parentOf[props.screen];
    const label = props.backLabel ?? parent;
    return (
      <div className="tm-screen-head compact">
        <button
          type="button"
          className="tm-screen-back"
          aria-label={`${t("Back to")} ${t(label)}`}
          onClick={() => props.onBack(parent)}
        >
          <ArrowLeft />
          {t(label)}
        </button>
        <h1 tabIndex={-1}>{props.title ?? t(props.screen)}</h1>
        <div className="tm-screen-trailing">{props.trailing}</div>
      </div>
    );
  }
  const summary =
    props.screen === "Agents" && props.groups ? (
      <AgentSummary groups={props.groups} />
    ) : props.screen === "Hosts" && props.hosts !== undefined ? (
      `${props.hosts} ${props.hosts === 1 ? "host" : "hosts"}${props.connected === undefined ? "" : `, ${props.connected} connected`}`
    ) : undefined;
  return (
    <div className="tm-screen-head large">
      <div className="tm-screen-titles">
        <h1>{t(props.screen)}</h1>
        {summary && <p>{summary}</p>}
      </div>
      {props.screen === "Hosts" && (
        <button
          type="button"
          className="tm-screen-action"
          aria-label={t("Add host")}
          onClick={props.onAdd}
        >
          <Plus size={18} />
        </button>
      )}
    </div>
  );
}
