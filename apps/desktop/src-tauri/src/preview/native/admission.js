// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

(async () => {
  const api = window.__TAURI_INTERNALS__;
  const invoke = api.invoke;
  const channel = (receive) => "__CHANNEL__:" + api.transformCallback(({ message }) => {
    if (message !== undefined) receive(message);
  });
  const idle = channel(() => {});
  const size = { cols: 80, rows: 24 };
  const step = (name) => { window.__admissionStep = name; };
  step("opening the local terminal");
  const terminal = await invoke("session_open", {
    project: "admission", folder: window.__admissionFolder, shell: null, size,
    onOutput: idle, onExit: idle,
  });
  const hosts = [];
  for (let index = 0; index < 32; index++) {
    step("saving host " + index);
    const label = "Admission fixture " + index;
    const response = await invoke("host_save", {
      host: { label, address: "fixture-" + index + ".invalid", settings: { user: "fixture" } },
    });
    hosts.push(response.hosts.find((host) => host.label === label).id);
  }
  const checked = [];
  for (const mode of ["direct", "fallback"]) {
    step("selecting " + mode);
    if (mode === "fallback") {
      const fetch = window.fetch.bind(window);
      window.fetch = (input, options) => String(input).endsWith("/local_home") && options?.method === "POST"
        ? Promise.reject(new TypeError("fixture protocol unavailable")) : fetch(input, options);
      let switched = false;
      try { await invoke("local_home"); } catch { switched = true; }
      window.fetch = fetch;
      if (!switched) throw new Error("Direct protocol was not in use");
    }
    const pending = [];
    for (const id of hosts) {
      step(mode + " waiting for prompt " + pending.length);
      const attempt = await invoke("host_open_begin", { hostId: id, kind: "shell" });
      let received;
      const prompt = new Promise((resolve) => { received = resolve; });
      const opened = invoke("host_connect", {
        id, attempt, size,
        onOutput: idle, onExit: idle, onPrompt: channel(received),
      }).then(() => "opened", (failure) => failure.code || failure.message || String(failure));
      const request = await Promise.race([prompt, opened.then((outcome) => {
        throw new Error("Open ended before the prompt: " + outcome);
      })]);
      if (request.prompt.kind !== "unknownHostKey") throw new Error("Unexpected prompt");
      pending.push({ id: request.id, opened });
    }
    step(mode + " reading home with all prompts open");
    if (typeof (await invoke("local_home")) !== "string") throw new Error("Missing home");
    step(mode + " writing to the open terminal");
    await invoke("session_write", { id: terminal, data: "x" });
    for (const { id, opened } of pending) {
      step(mode + " answering prompt " + id);
      if (!(await invoke("ssh_prompt_reply", { id, answer: { kind: "cancel" } })))
        throw new Error("Prompt reply did not reach the waiting connect");
      const result = await opened;
      if (!String(result).toLowerCase().includes("cancel")) throw new Error("Unexpected result " + result);
    }
    checked.push(mode);
  }
  step("closing the local terminal");
  await invoke("session_close", { id: terminal });
  return checked;
})().then((result) => { window.__admissionResult = result; },
  (error) => { window.__admissionResult = { failure: error.message || String(error) }; });
