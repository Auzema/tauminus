// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Every primitive on one page, loaded by e2e/design-primitives.spec.ts through
// the dev server (design-gallery.html). It is not part of the production
// build, which has index.html as its only entry.

import { StrictMode, useState } from "react";
import { createRoot } from "react-dom/client";

import "@/app/styles.css";

import {
  Button,
  Checkbox,
  Dialog,
  Field,
  IconButton,
  Menu,
  Pill,
  Radio,
  RadioGroup,
  Select,
  Sheet,
  Switch,
  TextInput,
  ToastProvider,
  TooltipLayer,
  useMenu,
  useToast,
  type DialogSize,
} from "./index.ts";
import { More } from "./icons.tsx";

function Gallery() {
  const [dialog, setDialog] = useState<DialogSize | null>(null);
  const [sheet, setSheet] = useState(false);
  const [role, setRole] = useState("viewer");
  const [on, setOn] = useState(false);
  const menu = useMenu();
  const longMenu = useMenu();
  const [zone, setZone] = useState("a");
  const [bare, setBare] = useState(false);
  const toast = useToast();
  return (
    <main style={{ display: "flex", flexDirection: "column", gap: 12, padding: 24, maxWidth: 520 }}>
      <TooltipLayer />
      <div style={{ display: "flex", gap: 8, alignItems: "center" }}>
        <Button variant="primary" busy>
          Saving
        </Button>
        <Button>Plain</Button>
        <Button size="sm">Small</Button>
        <Button disabled reason="Connect the host first">
          Upload
        </Button>
        <IconButton label="More actions" icon={<More />} kbd="Ctrl+M" />
        <Pill tone="busy">Saving</Pill>
        <Pill tone="ok">Saved</Pill>
      </div>
      <div style={{ display: "flex", gap: 8 }}>
        {(["sm", "confirmation", "md", "lg", "palette"] as const).map((size) => (
          <Button key={size} onClick={() => setDialog(size)}>
            {`Open ${size}`}
          </Button>
        ))}
        <Button onClick={() => setSheet(true)}>Open sheet</Button>
        <Button onClick={() => toast("Copied host name")}>Toast</Button>
      </div>
      <Select
        aria-label="Role"
        value={role}
        onChange={setRole}
        options={[
          { value: "viewer", label: "Viewer" },
          { value: "editor", label: "Editor" },
          { value: "owner", label: "Owner", disabled: true, reason: "Host owner only" },
          { value: "admin", label: "Admin" },
        ]}
      />
      <div
        role="treeitem"
        aria-selected="false"
        tabIndex={0}
        data-testid="row"
        style={{ padding: 8, border: "1px solid var(--tm-line)" }}
        {...menu.triggerProps}
      >
        dev-box
      </div>
      {menu.at ? (
        <Menu
          x={menu.at.x}
          y={menu.at.y}
          label="dev-box actions"
          onClose={menu.close}
          opener={menu.at.opener}
          items={[
            { label: "Add project", run: () => undefined },
            { label: "New terminal", reason: "dev-box is disconnected" },
          ]}
        />
      ) : null}
      <Select
        aria-label="Zone"
        value={zone}
        onChange={setZone}
        options={["a", "b", "c", "d", "e"].map((v) => ({ value: v, label: `Zone ${v}` }))}
      />
      <div
        role="treeitem"
        aria-selected="false"
        tabIndex={0}
        data-testid="long-row"
        style={{ padding: 8, border: "1px solid var(--tm-line)" }}
        {...longMenu.triggerProps}
      >
        long list
      </div>
      {longMenu.at ? (
        <Menu
          x={longMenu.at.x}
          y={longMenu.at.y}
          label="Long actions"
          onClose={longMenu.close}
          opener={longMenu.at.opener}
          items={Array.from({ length: 20 }, (_, i) => ({
            label: `Action ${i + 1}`,
            run: () => undefined,
          }))}
        />
      ) : null}
      <Button onClick={() => setBare(true)}>Open bare</Button>
      {bare ? (
        <Dialog title="Bare title" bare onClose={() => setBare(false)}>
          <p>No header here</p>
        </Dialog>
      ) : null}
      <Field label="Host name" hint="Shown in the sidebar">
        {(control) => <TextInput {...control} />}
      </Field>
      <Switch checked={on} onChange={setOn} label="Reconnect on start" />
      <Checkbox label="Remember" />
      <RadioGroup label="Authentication">
        <Radio name="auth" value="key" label="Key" defaultChecked />
        <Radio name="auth" value="password" label="Password" />
      </RadioGroup>
      {dialog ? (
        <Dialog title={`Dialog ${dialog}`} size={dialog} dirty onClose={() => setDialog(null)}>
          <TextInput aria-label="Name" />
        </Dialog>
      ) : null}
      {sheet ? (
        <Sheet label="Hosts" onClose={() => setSheet(false)}>
          <button type="button">dev-box</button>
        </Sheet>
      ) : null}
    </main>
  );
}

const root = document.getElementById("root");
if (root) {
  createRoot(root).render(
    <StrictMode>
      <ToastProvider>
        <Gallery />
      </ToastProvider>
    </StrictMode>,
  );
}
