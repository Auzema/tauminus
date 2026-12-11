// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { Button } from "@/design/Button.tsx";
import { Field, TextInput } from "@/design/Field.tsx";

export function TaskServicePort({ check }: { check: (port: number) => Promise<boolean> }) {
  const [input, setInput] = useState("");
  const [state, setState] = useState<"idle" | "checking" | "busy" | "free" | "unknown">("idle");
  const port = Number(input);
  const valid = /^\d{1,5}$/.test(input) && port > 0 && port <= 65535;
  const checkPort = async () => {
    if (!valid || state === "checking") return;
    setState("checking");
    try {
      setState((await check(port)) ? "busy" : "free");
    } catch {
      setState("unknown");
    }
  };
  return (
    <form
      aria-label="Task service port"
      onSubmit={(event) => {
        event.preventDefault();
        void checkPort();
      }}
    >
      <Field label="Local TCP port" hint="Check the IPv4 loopback port your task needs.">
        {(control) => (
          <TextInput
            {...control}
            inputMode="numeric"
            maxLength={5}
            value={input}
            disabled={state === "checking"}
            onChange={(event) => {
              setInput(event.currentTarget.value);
              setState("idle");
            }}
          />
        )}
      </Field>
      <Button type="submit" size="sm" disabled={!valid} busy={state === "checking"}>
        Check port
      </Button>
      <output>
        {state === "busy" &&
          `127.0.0.1:${port} was in use when checked. Local worktrees share this port. Choose a different port for this task.`}
        {state === "free" && `127.0.0.1:${port} was available when checked.`}
        {state === "unknown" && "Could not verify this port for the selected checkout."}
      </output>
    </form>
  );
}
