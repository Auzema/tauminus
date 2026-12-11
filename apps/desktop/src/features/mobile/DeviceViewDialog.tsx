// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field } from "@/design/Field.tsx";
import { Select } from "@/design/Select.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import type { LocalDeviceViewClient, LocalDeviceViewTarget } from "@/ipc/device-view.ts";

function onVisibility(change: () => void) {
  document.addEventListener("visibilitychange", change);
  return () => document.removeEventListener("visibilitychange", change);
}
const visible = () => document.visibilityState === "visible";
const keyOf = (target: LocalDeviceViewTarget) => target.platform + ":" + target.id;

function DeviceScreen({
  client,
  target,
}: {
  client: LocalDeviceViewClient;
  target: LocalDeviceViewTarget;
}) {
  const [frame, setFrame] = useState<string>();
  const [error, setError] = useState<string>();
  const active = useSyncExternalStore(onVisibility, visible);
  useEffect(() => {
    if (!active || error) return undefined;
    let closed = false;
    let timer: ReturnType<typeof setTimeout>;
    const capture = async () => {
      try {
        const png = await client.capture(target);
        if (closed) return;
        const src = "data:image/png;base64," + png;
        const image = new Image();
        image.src = src;
        try {
          await image.decode();
        } catch {
          throw new Error("The emulator returned an unreadable screen image.");
        }
        if (closed) return;
        setFrame(src);
        timer = setTimeout(() => void capture(), 1000);
      } catch (failure) {
        if (!closed && failure instanceof SessionCommandError && failure.code === "busy") {
          timer = setTimeout(() => void capture(), 1000);
          return;
        }
        if (!closed) {
          setFrame(undefined);
          setError(messageOf(failure));
        }
      }
    };
    void capture();
    return () => {
      closed = true;
      clearTimeout(timer);
    };
  }, [client, target, error, active]);
  if (error)
    return (
      <div role="alert">
        <p>{error}</p>
        <Button
          onClick={() => {
            setError(undefined);
          }}
        >
          Retry capture
        </Button>
      </div>
    );
  return frame ? (
    <img
      className="mx-auto max-h-[65vh] max-w-full object-contain"
      alt={"Screen of " + target.name}
      src={frame}
    />
  ) : (
    <output>Waiting for the emulator screen…</output>
  );
}

export function DeviceViewDialog({
  client,
  onClose,
}: {
  client: LocalDeviceViewClient;
  onClose: () => void;
}) {
  const [devices, setDevices] = useState<LocalDeviceViewTarget[]>();
  const [selected, select] = useState("");
  const [error, setError] = useState<string>();
  const generation = useRef(0);
  const list = useCallback(() => {
    const request = ++generation.current;
    client.list().then(
      (result) => {
        if (request === generation.current) setDevices(result);
      },
      (failure: unknown) => {
        if (request === generation.current) setError(messageOf(failure));
      },
    );
  }, [client]);
  useEffect(() => {
    list();
    return () => {
      generation.current += 1;
    };
  }, [list]);
  const refresh = () => {
    select("");
    setDevices(undefined);
    setError(undefined);
    list();
  };
  const target = devices?.find((item) => keyOf(item) === selected);
  return (
    <Dialog title="Local mobile emulator" size="lg" onClose={onClose}>
      <div className="flex flex-col gap-3">
        <div className="flex items-end gap-2">
          <Field label="Running device" className="min-w-0 flex-1">
            {(control) => (
              <Select
                {...control}
                className="w-full"
                value={selected}
                options={[
                  { value: "", label: "Choose a device" },
                  ...(devices ?? []).map((device) => ({
                    value: keyOf(device),
                    label: `${device.name} (${device.platform === "ios" ? "iOS" : "Android"}, ${device.id})`,
                  })),
                ]}
                onChange={select}
              />
            )}
          </Field>
          <Button onClick={refresh} disabled={devices === undefined && !error}>
            Refresh devices
          </Button>
        </div>
        {error ? (
          <p role="alert">{error}</p>
        ) : devices === undefined ? (
          <output>Looking for local emulators…</output>
        ) : (
          devices.length === 0 && (
            <output>
              No running emulator found. Start an Android emulator or an iOS Simulator on this
              computer, then refresh.
            </output>
          )
        )}
        {target && <DeviceScreen key={keyOf(target)} client={client} target={target} />}
      </div>
    </Dialog>
  );
}
