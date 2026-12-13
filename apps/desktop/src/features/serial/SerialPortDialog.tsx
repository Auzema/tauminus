// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type FormEvent, useCallback, useEffect, useId, useRef, useState } from "react";

import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import { Select } from "@/design/Select.tsx";

import type {
  EncodingSpec,
  FlowSpec,
  ParitySpec,
  SerialClient,
  SerialPortsView,
  SerialSpec,
} from "@/ipc/index.ts";

/** What most consoles use: 115200 8N1, no flow control. */
const CONSOLE_BAUD = 115_200;

/** Picks a serial port and its line settings, then opens it in a tab. */
export function SerialPortDialog({
  client,
  onOpen,
  onClose,
}: {
  client: SerialClient;
  onOpen: (port: SerialSpec) => void;
  onClose: () => void;
}) {
  const formId = useId();
  const [view, setView] = useState<SerialPortsView | undefined>();
  const [error, setError] = useState<string | undefined>();
  const [initialPath, setInitialPath] = useState<string>();
  const [editedPath, setEditedPath] = useState<string>();
  const path = editedPath ?? initialPath ?? "";
  const [baud, setBaud] = useState(CONSOLE_BAUD);
  const [dataBits, setDataBits] = useState(8);
  const [parity, setParity] = useState<ParitySpec>("none");
  const [stopBits, setStopBits] = useState(1);
  const [flow, setFlow] = useState<FlowSpec>("none");
  const [encoding, setEncoding] = useState<EncodingSpec>("UTF-8");
  const leave = useRef<((then: () => void) => void) | null>(null);
  const revision = useRef(0);
  const list = useCallback(() => {
    const request = ++revision.current;
    client.ports().then(
      (listed) => {
        if (request !== revision.current) return;
        setView(listed);
        setError(undefined);
        setInitialPath((first) => first ?? listed.ports[0]?.path);
      },
      (failure: unknown) => {
        if (request === revision.current)
          setError(failure instanceof Error ? failure.message : String(failure));
      },
    );
  }, [client]);
  useEffect(() => {
    list();
    return () => {
      revision.current += 1;
    };
  }, [list]);
  const rates = (view?.baudRates ?? [CONSOLE_BAUD]).filter(
    (rate) => Number.isInteger(rate) && rate >= 300 && rate <= 2_000_000,
  );
  const validBaud = rates.includes(baud);
  const ready = Boolean(path.trim()) && validBaud;
  const dirty =
    path !== (initialPath ?? "") ||
    baud !== CONSOLE_BAUD ||
    dataBits !== 8 ||
    parity !== "none" ||
    stopBits !== 1 ||
    flow !== "none" ||
    encoding !== "UTF-8";
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!ready) return;
    onOpen({ path: path.trim(), baud, dataBits, parity, stopBits, flow, encoding });
  };
  const listId = useId();
  return (
    <Dialog
      title="Open a serial port"
      size="sm"
      dirty={dirty}
      leaveRef={leave}
      onClose={onClose}
      footer={
        <>
          <Button onClick={() => leave.current?.(onClose)}>Cancel</Button>
          <Button
            type="submit"
            form={formId}
            variant="primary"
            disabled={!ready}
            {...(!ready && {
              reason: !path.trim() ? "Enter a port path" : "Choose a supported speed",
            })}
          >
            Open
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={submit} className="flex flex-col gap-3">
        <Field label="Port">
          {(control) => (
            <div className="flex gap-2">
              <TextInput
                {...control}
                data-autofocus
                className="font-mono"
                value={path}
                list={listId}
                required
                spellCheck={false}
                placeholder={view?.ports.length === 0 ? "None found; type a path" : "/dev/ttyUSB0"}
                onChange={(e) => setEditedPath(e.target.value)}
              />
              <Button size="sm" onClick={list}>
                Refresh
              </Button>
            </div>
          )}
        </Field>
        <datalist id={listId}>
          {view?.ports.map((port) => (
            <option key={port.path} value={port.path}>
              {port.description || port.path}
            </option>
          ))}
        </datalist>
        {error && (
          <p role="alert" className="text-xs text-error">
            {error}
          </p>
        )}
        {view && view.ports.length > 0 && (
          <ul aria-label="Attached ports" className="text-xs opacity-70">
            {view.ports.map((port) => (
              <li key={port.path}>
                <span className="font-mono">{port.path}</span>
                {port.description && <span className="block">{port.description}</span>}
              </li>
            ))}
          </ul>
        )}
        <div className="grid grid-cols-2 gap-2">
          <label className="flex flex-col gap-1" htmlFor={`${formId}-baud`}>
            Speed (baud)
            <Select
              id={`${formId}-baud`}
              value={String(baud)}
              options={rates.map((rate) => ({ value: String(rate), label: String(rate) }))}
              onChange={(v) => setBaud(Number(v))}
            />
          </label>
          <label className="flex flex-col gap-1" htmlFor={`${formId}-bits`}>
            Data bits
            <Select
              id={`${formId}-bits`}
              value={String(dataBits)}
              options={[8, 7, 6, 5].map((bits) => ({ value: String(bits), label: String(bits) }))}
              onChange={(v) => setDataBits(Number(v))}
            />
          </label>
          <label className="flex flex-col gap-1" htmlFor={`${formId}-parity`}>
            Parity
            <Select
              id={`${formId}-parity`}
              value={parity}
              options={[
                { value: "none", label: "None" },
                { value: "odd", label: "Odd" },
                { value: "even", label: "Even" },
              ]}
              onChange={(v) => setParity(parityChoice(v))}
            />
          </label>
          <label className="flex flex-col gap-1" htmlFor={`${formId}-stop`}>
            Stop bits
            <Select
              id={`${formId}-stop`}
              value={String(stopBits)}
              options={[
                { value: "1", label: "1" },
                { value: "2", label: "2" },
              ]}
              onChange={(v) => setStopBits(Number(v))}
            />
          </label>
          <label className="flex flex-col gap-1" htmlFor={`${formId}-flow`}>
            Flow control
            <Select
              id={`${formId}-flow`}
              value={flow}
              options={[
                { value: "none", label: "None" },
                { value: "software", label: "XON/XOFF" },
                { value: "hardware", label: "RTS/CTS" },
              ]}
              onChange={(v) => setFlow(flowChoice(v))}
            />
          </label>
          <label className="flex flex-col gap-1" htmlFor={`${formId}-charset`}>
            Character set
            <Select
              id={`${formId}-charset`}
              value={encoding}
              options={ENCODINGS.map((name) => ({ value: name, label: name }))}
              onChange={(v) => setEncoding(encodingChoice(v))}
            />
          </label>
        </div>
      </form>
    </Dialog>
  );
}

const ENCODINGS: readonly EncodingSpec[] = [
  "UTF-8",
  "windows-1252",
  "ISO-8859-2",
  "windows-1251",
  "KOI8-R",
  "Shift_JIS",
  "EUC-JP",
  "gb18030",
  "Big5",
  "EUC-KR",
];

function encodingChoice(value: string): EncodingSpec {
  return ENCODINGS.find((name) => name === value) ?? "UTF-8";
}

function parityChoice(value: string): ParitySpec {
  return value === "odd" || value === "even" ? value : "none";
}

function flowChoice(value: string): FlowSpec {
  return value === "software" || value === "hardware" ? value : "none";
}
