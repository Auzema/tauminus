// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import locations from "./pager-location.sh?raw";
import posix from "./file-pager.sh?raw";
import windows from "./file-pager.ps1?raw";

// The host decodes base64 in awk with the program file-pager.sh keeps: no base64
// program is needed, which a BusyBox host may not have.
const decoder = /^b64='([^'\\]+)'$/mu.exec(posix)?.[1];
if (!decoder) throw new Error("file-pager.sh has no base64 decoder");

const base64 = (bytes: Uint8Array) =>
  btoa(Array.from(bytes, (b) => String.fromCharCode(b)).join(""));
const encode = (value: string) => base64(new TextEncoder().encode(value));

// Continue long base64 words across physical lines so cooked PTYs can accept
// the complete command even when both project and relative paths are long.
const shellData = (value: string) => "'" + (value.match(/.{1,768}/gu) ?? []).join("'\\\n'") + "'";

/** Keep the fixed host programs within interactive command-line limits. */
async function compressed(program: string): Promise<string> {
  const stream = new Blob([program]).stream().pipeThrough(new CompressionStream("gzip"));
  return base64(new Uint8Array(await new Response(stream).arrayBuffer()));
}

export async function filePagerCommand(
  root: string,
  path: string,
  reader: string | null = null,
): Promise<string> {
  const folder = encode(root);
  const file = encode(path);
  if (!/^(?:[a-z]:[\\/]|\\\\)/iu.test(root)) {
    if (reader !== null && !/^[a-f0-9]{64}$/u.test(reader))
      throw new Error("Invalid pager helper digest");
    const source = await compressed(
      ((reader ? locations + "\n" : "") + posix).replace(/^[ \t]*#[^\n]*$/gmu, ""),
    );
    // Only the fixed program uses the pipe. Its pager receives the checked file descriptor.
    // awk turns the base64 into octal escapes and printf %b into the gzip bytes.
    return `printf %s ${shellData(source)} | awk '${decoder}' | sh -c 'printf %b "$(cat)"' | gzip -dc | sh -s -- ${shellData(folder)} ${shellData(file)} '${reader ?? ""}'`;
  }
  const source = await compressed(
    windows.replace("__ROOT_DATA__", folder).replace("__FILE_DATA__", file),
  );
  // The bootstrap has only fixed syntax and base64. It can be passed through cmd
  // or PowerShell unchanged, including when a path contains quotes or shell syntax.
  return `powershell.exe -NoProfile -Command "& ([ScriptBlock]::Create([IO.StreamReader]::new([IO.Compression.GzipStream]::new([IO.MemoryStream]::new([Convert]::FromBase64String('${source}')),[IO.Compression.CompressionMode]::Decompress)).ReadToEnd()))"`;
}
