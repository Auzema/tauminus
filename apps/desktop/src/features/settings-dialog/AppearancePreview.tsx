// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Folder, Server, TerminalMark } from "@/design/icons.tsx";
import { useUiText } from "@/design/language.ts";

export function AppearancePreview() {
  const t = useUiText();
  return (
    <figure className="tm-set-preview" aria-label={t("Interface preview")}>
      <div>
        <Server />
        <strong>{t("Host")}</strong>
        <span>{t("Connected")}</span>
      </div>
      <div>
        <Folder />
        {t("Project")}
      </div>
      <div>
        <TerminalMark />
        {t("Session")}
        <span>{t("Running")}</span>
      </div>
    </figure>
  );
}
