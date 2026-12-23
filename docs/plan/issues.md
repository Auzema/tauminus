# Issue index

> History: the tmux and Herdr parts below no longer apply. See [ADR 0052](../adr/0052-remove-tmux-and-herdr.md).

Plan ids and their GitHub issues for the EPIC [#91](https://github.com/KKloudTarus/tauminus/issues/91). The plan is in [epic.md](epic.md).

## M1 Clear the ground

| Plan id | Issue | Title |
|---|---|---|
| `M1-01` | [#92](https://github.com/KKloudTarus/tauminus/issues/92) | docs(spec): amend the sidebar, launcher, serial and Disabled rules |
| `M1-02` | [#93](https://github.com/KKloudTarus/tauminus/issues/93) | docs(adr): add ADR 0042 for device state and mark stale ADRs |
| `M1-03` | [#94](https://github.com/KKloudTarus/tauminus/issues/94) | docs: rewrite architecture, roadmap, README and parity notes |
| `M1-04` | [#95](https://github.com/KKloudTarus/tauminus/issues/95) | refactor!: remove the AI assistant stack |
| `M1-05` | [#96](https://github.com/KKloudTarus/tauminus/issues/96) | refactor!: remove the external editor flow for remote files |
| `M1-06` | [#97](https://github.com/KKloudTarus/tauminus/issues/97) | build(xtask): check adapter edges against ADR 0003 |
| `M1-07` | [#98](https://github.com/KKloudTarus/tauminus/issues/98) | feat(design): add design tokens, bundled fonts and status colours |
| `M1-08` | [#99](https://github.com/KKloudTarus/tauminus/issues/99) | feat(design): add Dialog, Select, Menu, Tooltip and control primitives |
| `M1-09` | [#100](https://github.com/KKloudTarus/tauminus/issues/100) | feat(store): add state.db for workspace and device state |
| `M1-10` | [#101](https://github.com/KKloudTarus/tauminus/issues/101) | feat(settings): add the settings store with App and Host scopes |
| `M1-11` | [#102](https://github.com/KKloudTarus/tauminus/issues/102) | feat(app): add the window frame and split the shell into commands |
| `M1-12` | [#103](https://github.com/KKloudTarus/tauminus/issues/103) | test(e2e): rebuild the e2e harness and screen captures |
| `M1-13` | [#104](https://github.com/KKloudTarus/tauminus/issues/104) | test(e2e): run the M1 demo as an automated test |

## M2 Workspace tree and tabs

| Plan id | Issue | Title |
|---|---|---|
| `M2-01` | [#105](https://github.com/KKloudTarus/tauminus/issues/105) | docs(adr): amend ADR 0040 and define one shortcut registry |
| `M2-02` | [#106](https://github.com/KKloudTarus/tauminus/issues/106) | refactor(workspace)!: move workspaces from webview storage to state.db |
| `M2-03` | [#107](https://github.com/KKloudTarus/tauminus/issues/107) | feat(projects): add the Project type, store and commands |
| `M2-04` | [#108](https://github.com/KKloudTarus/tauminus/issues/108) | feat(hosts): model This computer and the Home project |
| `M2-05` | [#109](https://github.com/KKloudTarus/tauminus/issues/109) | feat(sidebar): render the host tree with projects and tabs |
| `M2-06` | [#110](https://github.com/KKloudTarus/tauminus/issues/110) | feat(sidebar): reorder hosts and projects by drag and keyboard |
| `M2-07` | [#111](https://github.com/KKloudTarus/tauminus/issues/111) | feat(sidebar): add row menus for hosts, projects and tabs |
| `M2-08` | [#112](https://github.com/KKloudTarus/tauminus/issues/112) | feat(projects): add the project dialog with a folder browser |
| `M2-09` | [#113](https://github.com/KKloudTarus/tauminus/issues/113) | feat(workspace): add the project tab strip and tab menu |
| `M2-10` | [#114](https://github.com/KKloudTarus/tauminus/issues/114) | feat(workspace): restyle split panes with maximise and dimming |
| `M2-11` | [#115](https://github.com/KKloudTarus/tauminus/issues/115) | feat(workspace): add the New tab launcher |
| `M2-12` | [#116](https://github.com/KKloudTarus/tauminus/issues/116) | feat(palette): rebuild the command palette with groups and ranking |
| `M2-13` | [#117](https://github.com/KKloudTarus/tauminus/issues/117) | feat(sidebar): add the icon rail and host flyouts |
| `M2-14` | [#118](https://github.com/KKloudTarus/tauminus/issues/118) | feat(layout): persist panel sizes per device and add Reset layout |
| `M2-15` | [#119](https://github.com/KKloudTarus/tauminus/issues/119) | feat(start): restore at launch and add the Start screen |
| `M2-16` | [#120](https://github.com/KKloudTarus/tauminus/issues/120) | feat(settings): add the Settings dialog with scope, search and Apply |
| `M2-18` | [#121](https://github.com/KKloudTarus/tauminus/issues/121) | feat(projects): show forge owner avatars fetched by the backend |
| `M2-17` | [#122](https://github.com/KKloudTarus/tauminus/issues/122) | test(e2e): run the M2 demo as an automated test |

## M3 Hosts and connections

| Plan id | Issue | Title |
|---|---|---|
| `M3-01` | [#123](https://github.com/KKloudTarus/tauminus/issues/123) | docs(adr): add ADR 0043 for host installs and amend ADR 0017 |
| `M3-02` | [#124](https://github.com/KKloudTarus/tauminus/issues/124) | feat(links): own one link per host with heartbeat and retry ladder |
| `M3-03` | [#125](https://github.com/KKloudTarus/tauminus/issues/125) | feat(hosts): show host status on three axes and cached panes |
| `M3-04` | [#126](https://github.com/KKloudTarus/tauminus/issues/126) | feat(preflight): probe OS, shells, agent CLIs and runtimes |
| `M3-05` | [#127](https://github.com/KKloudTarus/tauminus/issues/127) | feat(preflight): install tmux or Herdr Core on the user's action |
| `M3-06` | [#128](https://github.com/KKloudTarus/tauminus/issues/128) | feat(hosts): build Add host steps Connection and Verify identity |
| `M3-07` | [#129](https://github.com/KKloudTarus/tauminus/issues/129) | feat(hosts): build Add host steps Preflight, Environment and Ready |
| `M3-08` | [#130](https://github.com/KKloudTarus/tauminus/issues/130) | feat(hosts): import hosts from SSH config inside Add host |
| `M3-09` | [#131](https://github.com/KKloudTarus/tauminus/issues/131) | feat(hosttools): add the Host tools dialog and its Hosts page |
| `M3-10` | [#132](https://github.com/KKloudTarus/tauminus/issues/132) | feat(hosts): add disable, key review and the delete host flow |
| `M3-11` | [#133](https://github.com/KKloudTarus/tauminus/issues/133) | feat(settings): add the Terminal and Connections groups |
| `M3-12` | [#134](https://github.com/KKloudTarus/tauminus/issues/134) | feat(terminal): gate clipboard access and show paste targets |
| `M3-13` | [#135](https://github.com/KKloudTarus/tauminus/issues/135) | test(e2e): run the M3 demo as an automated test |

## M4 Runtimes and session discovery

| Plan id | Issue | Title |
|---|---|---|
| `M4-01` | [#136](https://github.com/KKloudTarus/tauminus/issues/136) | docs(adr): add ADR 0044 for runtimes and the Herdr adapter |
| `M4-02` | [#137](https://github.com/KKloudTarus/tauminus/issues/137) | feat(domain): add runtime types, session keys and placement |
| `M4-03` | [#138](https://github.com/KKloudTarus/tauminus/issues/138) | feat(runtime): scan tmux sessions into a host inventory |
| `M4-04` | [#139](https://github.com/KKloudTarus/tauminus/issues/139) | refactor(tmux)!: attach sessions by verified key as tabs |
| `M4-05` | [#140](https://github.com/KKloudTarus/tauminus/issues/140) | feat(runtime): add the Herdr adapter and Herdr projects |
| `M4-06` | [#141](https://github.com/KKloudTarus/tauminus/issues/141) | feat(sidebar): show proposed and unassigned sessions in the tree |
| `M4-07` | [#142](https://github.com/KKloudTarus/tauminus/issues/142) | feat(runtime): add the Assign session dialog |
| `M4-08` | [#143](https://github.com/KKloudTarus/tauminus/issues/143) | feat(workspace): add Detach or End on close and Session info |
| `M4-09` | [#144](https://github.com/KKloudTarus/tauminus/issues/144) | feat(start): verify sessions on restore and show restore banners |
| `M4-10` | [#145](https://github.com/KKloudTarus/tauminus/issues/145) | feat(app): add tray, Close and Quit with an impact list |
| `M4-11` | [#146](https://github.com/KKloudTarus/tauminus/issues/146) | feat(workspace): save, name and restore workspaces |
| `M4-12` | [#147](https://github.com/KKloudTarus/tauminus/issues/147) | test(e2e): run the M4 demo as an automated test |

## M5 Agents and the Agents list

| Plan id | Issue | Title |
|---|---|---|
| `M5-01` | [#148](https://github.com/KKloudTarus/tauminus/issues/148) | docs(adr): run the status spike and amend ADR 0037 |
| `M5-02` | [#149](https://github.com/KKloudTarus/tauminus/issues/149) | feat(domain): add the two-layer agent status machine |
| `M5-03` | [#150](https://github.com/KKloudTarus/tauminus/issues/150) | feat(agents): add launch plans and the capability matrix |
| `M5-04` | [#151](https://github.com/KKloudTarus/tauminus/issues/151) | feat(agents): record hook events in a host journal and read them |
| `M5-05` | [#152](https://github.com/KKloudTarus/tauminus/issues/152) | feat(agents): add the headless screen model and screen rules |
| `M5-06` | [#153](https://github.com/KKloudTarus/tauminus/issues/153) | feat(agents): add the AgentSessions use case and the send gate |
| `M5-07` | [#154](https://github.com/KKloudTarus/tauminus/issues/154) | feat(agents): launch agents from New tab and add their settings |
| `M5-08` | [#155](https://github.com/KKloudTarus/tauminus/issues/155) | feat(agents): build the Agents region and list |
| `M5-09` | [#156](https://github.com/KKloudTarus/tauminus/issues/156) | feat(agents): add tab status, cancel and Resume conversation |
| `M5-10` | [#157](https://github.com/KKloudTarus/tauminus/issues/157) | feat(app): add the Needs input popover and activity marks |
| `M5-11` | [#158](https://github.com/KKloudTarus/tauminus/issues/158) | feat(agents): add Explain status to Session info |
| `M5-12` | [#159](https://github.com/KKloudTarus/tauminus/issues/159) | feat(notify): add agent notifications with hold and rate limits |
| `M5-13` | [#160](https://github.com/KKloudTarus/tauminus/issues/160) | feat(input): send broadcast, snippets and triggers through one gate |
| `M5-14` | [#161](https://github.com/KKloudTarus/tauminus/issues/161) | test(e2e): run the M5 demo as an automated test |

## M6 Guarded hosts and agent safety

| Plan id | Issue | Title |
|---|---|---|
| `M6-01` | [#162](https://github.com/KKloudTarus/tauminus/issues/162) | docs(adr): add ADR 0045 for the guard helper and amend ADR 0006 |
| `M6-02` | [#163](https://github.com/KKloudTarus/tauminus/issues/163) | feat(guard): add policy revisions and verdict classes |
| `M6-03` | [#164](https://github.com/KKloudTarus/tauminus/issues/164) | feat(guard): ask for the typed host name on production hosts |
| `M6-04` | [#165](https://github.com/KKloudTarus/tauminus/issues/165) | feat(guard): build the tauminus-guard helper with check and broker |
| `M6-05` | [#166](https://github.com/KKloudTarus/tauminus/issues/166) | feat(guard): run the broker from the desktop and install the helper |
| `M6-06` | [#167](https://github.com/KKloudTarus/tauminus/issues/167) | feat(agents): wire Claude Code tool calls to the guard |
| `M6-07` | [#168](https://github.com/KKloudTarus/tauminus/issues/168) | feat(agents): wire Codex and gate other CLIs on guarded hosts |
| `M6-08` | [#169](https://github.com/KKloudTarus/tauminus/issues/169) | feat(agents): add supervised and full-access modes |
| `M6-09` | [#170](https://github.com/KKloudTarus/tauminus/issues/170) | feat(guard): record tool calls, approvals and denials as sealed events |
| `M6-10` | [#171](https://github.com/KKloudTarus/tauminus/issues/171) | feat(guard): show held agent tool calls for approval |
| `M6-11` | [#172](https://github.com/KKloudTarus/tauminus/issues/172) | test(e2e): run the M6 demo as an automated test |

Note (2026-12-14): PR #818 ([#815](https://github.com/KKloudTarus/tauminus/issues/815)) took the prod guard out of the first release and removed what `M6-02`, `M6-03`, `M6-06`, `M6-07`, `M6-09` and `M6-10` added (#163, #164, #167, #168, #170, #171), and the check and broker modes of `M6-04` and `M6-05` (#165, #166). The helper binary and its install stay for the status hook, the journal and supervised Codex. The modes of `M6-08` (#169) ship. The `M6-11` demo (#172) needs the guard. [#814](https://github.com/KKloudTarus/tauminus/issues/814) brings the removed parts back.

## M7 Files, editor and Git

| Plan id | Issue | Title |
|---|---|---|
| `M7-01` | [#173](https://github.com/KKloudTarus/tauminus/issues/173) | docs(adr): amend ADR 0041 and ADR 0010 for file access |
| `M7-02` | [#174](https://github.com/KKloudTarus/tauminus/issues/174) | feat(fs): add project file commands for local and remote hosts |
| `M7-03` | [#175](https://github.com/KKloudTarus/tauminus/issues/175) | feat(inspector): add the Inspector and the file tree |
| `M7-04` | [#176](https://github.com/KKloudTarus/tauminus/issues/176) | feat(files): create, rename, move and copy in the file tree |
| `M7-05` | [#177](https://github.com/KKloudTarus/tauminus/issues/177) | feat(editor): add the CodeMirror 6 editor view |
| `M7-06` | [#178](https://github.com/KKloudTarus/tauminus/issues/178) | feat(editor): save with eligibility checks, conflicts and Save as |
| `M7-07` | [#179](https://github.com/KKloudTarus/tauminus/issues/179) | feat(editor): preview images and Markdown and handle large files |
| `M7-08` | [#180](https://github.com/KKloudTarus/tauminus/issues/180) | feat(git): add status, diff, stage and commit commands |
| `M7-09` | [#181](https://github.com/KKloudTarus/tauminus/issues/181) | feat(git): build the Changes panel |
| `M7-10` | [#182](https://github.com/KKloudTarus/tauminus/issues/182) | feat(git): open diffs as tabs with unified and side-by-side views |
| `M7-11` | [#183](https://github.com/KKloudTarus/tauminus/issues/183) | feat(git): send line notes from a diff to an agent |
| `M7-12` | [#184](https://github.com/KKloudTarus/tauminus/issues/184) | feat(agents): send paths and uploaded files to an agent |
| `M7-13` | [#185](https://github.com/KKloudTarus/tauminus/issues/185) | test(e2e): run the M7 demo as an automated test |

## M8 Transfers, tunnels and preview

| Plan id | Issue | Title |
|---|---|---|
| `M8-01` | [#186](https://github.com/KKloudTarus/tauminus/issues/186) | docs(adr): add ADR 0046 for the preview view and amend ADR 0010 |
| `M8-02` | [#187](https://github.com/KKloudTarus/tauminus/issues/187) | feat(transfer): add queue states, pause and a concurrency setting |
| `M8-03` | [#188](https://github.com/KKloudTarus/tauminus/issues/188) | feat(hosttools): build the two-pane SFTP page |
| `M8-04` | [#189](https://github.com/KKloudTarus/tauminus/issues/189) | feat(transfer): resolve name conflicts per file and per group |
| `M8-05` | [#190](https://github.com/KKloudTarus/tauminus/issues/190) | feat(transfer): add the collapsed queue and status bar work |
| `M8-06` | [#191](https://github.com/KKloudTarus/tauminus/issues/191) | feat(transfer): copy between two remote hosts and keep metadata |
| `M8-07` | [#192](https://github.com/KKloudTarus/tauminus/issues/192) | feat(tunnels): add service state, port conflicts and Apply |
| `M8-08` | [#193](https://github.com/KKloudTarus/tauminus/issues/193) | feat(hosttools): build the Tunnels page |
| `M8-09` | [#194](https://github.com/KKloudTarus/tauminus/issues/194) | feat(inspector): add Ports with services and a port scan |
| `M8-10` | [#195](https://github.com/KKloudTarus/tauminus/issues/195) | feat(preview): add the isolated preview view and checked forward |
| `M8-11` | [#196](https://github.com/KKloudTarus/tauminus/issues/196) | feat(preview): add the web preview tab |
| `M8-12` | [#197](https://github.com/KKloudTarus/tauminus/issues/197) | test(e2e): run the M8 demo as an automated test |

## M9 Host tools, Settings and updates

| Plan id | Issue | Title |
|---|---|---|
| `M9-01` | [#198](https://github.com/KKloudTarus/tauminus/issues/198) | docs(adr): amend ADR 0030, 0012 and 0023 for this milestone |
| `M9-02` | [#199](https://github.com/KKloudTarus/tauminus/issues/199) | feat(hosttools): build Keys and vaults with known hosts |
| `M9-03` | [#200](https://github.com/KKloudTarus/tauminus/issues/200) | feat(hosttools): build snippets in Terminal tools |
| `M9-04` | [#201](https://github.com/KKloudTarus/tauminus/issues/201) | feat(hosttools): build session logs and history in Terminal tools |
| `M9-05` | [#202](https://github.com/KKloudTarus/tauminus/issues/202) | feat(terminal): show history suggestions on bash and sh |
| `M9-06` | [#203](https://github.com/KKloudTarus/tauminus/issues/203) | feat(settings): add the remaining groups and diagnostics |
| `M9-07` | [#204](https://github.com/KKloudTarus/tauminus/issues/204) | feat(sync): sync projects and settings and move sync into Settings |
| `M9-08` | [#205](https://github.com/KKloudTarus/tauminus/issues/205) | feat(settings): add the keyboard shortcut editor |
| `M9-09` | [#206](https://github.com/KKloudTarus/tauminus/issues/206) | feat(updates): update the app in two steps with a restart list |
| `M9-10` | [#207](https://github.com/KKloudTarus/tauminus/issues/207) | feat(updates): check and update host dependencies per host |
| `M9-11` | [#208](https://github.com/KKloudTarus/tauminus/issues/208) | feat(settings): move highlight sets and triggers into Settings |
| `M9-12` | [#209](https://github.com/KKloudTarus/tauminus/issues/209) | refactor(app)!: delete the legacy dialog bridge and old shell |
| `M9-13` | [#210](https://github.com/KKloudTarus/tauminus/issues/210) | test(e2e): run the M9 demo as an automated test |

## M10 Phone layout

| Plan id | Issue | Title |
|---|---|---|
| `M10-01` | [#211](https://github.com/KKloudTarus/tauminus/issues/211) | docs(spec): map phone screens and set the phone breakpoint |
| `M10-02` | [#212](https://github.com/KKloudTarus/tauminus/issues/212) | feat(mobile): add the phone shell, bottom tab bar and phone tokens |
| `M10-03` | [#213](https://github.com/KKloudTarus/tauminus/issues/213) | feat(mobile): add phone headers with a collapsing title |
| `M10-04` | [#214](https://github.com/KKloudTarus/tauminus/issues/214) | feat(mobile): build the Terminal tab with a tab and pane sheet |
| `M10-05` | [#215](https://github.com/KKloudTarus/tauminus/issues/215) | feat(mobile): add the key row, Ctrl latch, composer and smart keys |
| `M10-06` | [#216](https://github.com/KKloudTarus/tauminus/issues/216) | feat(mobile): build the Agents tab with swipe and long press |
| `M10-07` | [#217](https://github.com/KKloudTarus/tauminus/issues/217) | feat(mobile): build the Hosts tab with host cards |
| `M10-08` | [#218](https://github.com/KKloudTarus/tauminus/issues/218) | feat(mobile): build More and its screens |
| `M10-09` | [#219](https://github.com/KKloudTarus/tauminus/issues/219) | feat(mobile): make dialogs full screen and fix landscape and keyboard |
| `M10-10` | [#220](https://github.com/KKloudTarus/tauminus/issues/220) | test(e2e): run the M10 demo as an automated test |

## M11 Security and performance

| Plan id | Issue | Title |
|---|---|---|
| `M11-01` | [#221](https://github.com/KKloudTarus/tauminus/issues/221) | docs(security): write the threat model for the new surfaces |
| `M11-02` | [#222](https://github.com/KKloudTarus/tauminus/issues/222) | test(bench): run the terminal budgets on the new shell in CI |
| `M11-03` | [#223](https://github.com/KKloudTarus/tauminus/issues/223) | perf(session): measure memory and limits with many sessions |
| `M11-04` | [#224](https://github.com/KKloudTarus/tauminus/issues/224) | test(bench): gate the editor budgets of ADR 0041 |
| `M11-05` | [#225](https://github.com/KKloudTarus/tauminus/issues/225) | perf(ui): keep lists fast at 10 000 hosts and 500 agents |
| `M11-06` | [#226](https://github.com/KKloudTarus/tauminus/issues/226) | fix(ipc): audit capabilities and bound every command input |
| `M11-07` | [#227](https://github.com/KKloudTarus/tauminus/issues/227) | fix(guard): close threat review findings and fuzz the helper |
| `M11-08` | [#228](https://github.com/KKloudTarus/tauminus/issues/228) | fix(vault): verify secret flow, logs and sync contents |
| `M11-09` | [#229](https://github.com/KKloudTarus/tauminus/issues/229) | build(deps): audit dependencies and licences added in the EPIC |
| `M11-10` | [#230](https://github.com/KKloudTarus/tauminus/issues/230) | chore: remove dead code and finish the docs |
| `M11-11` | [#231](https://github.com/KKloudTarus/tauminus/issues/231) | test(e2e): run the EPIC demo and budget report on three platforms |

## Release and follow-ups

Issues outside the plan ids that track release 0.1.0 (2026-12-13) and the work after it. States as of 2026-12-14. [epic.md](epic.md#release-v010-scope) says how they relate to the plan.

| Issue | State | Scope |
|---|---|---|
| [#689](https://github.com/KKloudTarus/tauminus/issues/689) | Open | Release-scope tracker for worktrees and the task loop. 1-R8, 12-R7, 26-R4 to 26-R9 and 27-R9 shipped. 16-R5 shipped with tool calls on the timeline; its approval and denial markers moved to [#814](https://github.com/KKloudTarus/tauminus/issues/814) when PR #818 removed them. 26-R1 to 26-R3 stay open, with fan-out and the compare view in [#851](https://github.com/KKloudTarus/tauminus/issues/851). |
| [#692](https://github.com/KKloudTarus/tauminus/issues/692) | Open | Release-scope tracker for the Hub, team vaults, team logs, the admin log, import mapping, export and backup. 16-R4 shipped. |
| [#693](https://github.com/KKloudTarus/tauminus/issues/693) | Closed | Project file and directory suggestions, the paths part of 15-R4. Shipped in 0.1.0 under the [ADR 0023 amendment](../adr/0023-command-completion.md#project-file-and-directory-suggestions). |
| [#694](https://github.com/KKloudTarus/tauminus/issues/694) | Closed | Cloud VMs through the user's own cloud CLI and managed VMs (30-R1 to 30-R4, 31-R5), merged in PR #766. |
| [#807](https://github.com/KKloudTarus/tauminus/issues/807) | Open | Post-release: decide whether workers need a concurrency limit (26-R4). |
| [#808](https://github.com/KKloudTarus/tauminus/issues/808) | Open | Post-release: agent runs started by external events and schedules (29-R2 to 29-R7, 31-R4, 31-R7 webhook part). |
| [#809](https://github.com/KKloudTarus/tauminus/issues/809) | Open | Post-release: GitHub and Linear workflows (29-R1, issue-started worktrees of 26-R2, checks and review comments of 26-R6). |
| [#810](https://github.com/KKloudTarus/tauminus/issues/810) | Open | Post-release: daemon, relay, phone apps, several devices in one session, agent sleep, the language setting, settings stored on the host and live terminal sharing (10-R3 to 10-R6, 10-R10, 19-R4 to 19-R9, 22.1-R3, 22.2-R2, 23-R7 to 23-R10, 31-R2, 31-R6 relay part, 31-R8 to 31-R10). PR #772 delivers agent sleep (10-R10), the language setting (22.1-R3) and the default runtime stored on the host (22.2-R2); the rest moved on 2026-12-15 to the six issues below. |
| [#986](https://github.com/KKloudTarus/tauminus/issues/986) | Open | Post-release: agent screen-rule overrides stored on the host (22.2-R2, rest). |
| [#987](https://github.com/KKloudTarus/tauminus/issues/987) | Open | Post-release: phone pairing and Take control of a running session (10-R3 to 10-R6, 10-R10 remote-controller exclusion, 23-R10, 31-R2, 31-R9, 31-R10). |
| [#988](https://github.com/KKloudTarus/tauminus/issues/988) | Open | Post-release: live terminal sharing (19-R4 to 19-R9). |
| [#989](https://github.com/KKloudTarus/tauminus/issues/989) | Open | Post-release: relay stores and logs only ciphertext, with observations (31-R6 relay part). |
| [#990](https://github.com/KKloudTarus/tauminus/issues/990) | Open | Post-release: native phone entry point, input and suspend/return (23-R7, 23-R8). |
| [#991](https://github.com/KKloudTarus/tauminus/issues/991) | Open | Post-release: wake-only push and push-key selection (23-R9, 31-R2 push part, 31-R8). |
| [#811](https://github.com/KKloudTarus/tauminus/issues/811) | Open | Post-release: chat view, Design Mode and the emulator view (14.3-R3, 14.3-R4, 28-R1 to 28-R5). PDF preview (14.3-R5) shipped. |
| [#814](https://github.com/KKloudTarus/tauminus/issues/814) | Open | Post-release: bring the prod guard back (G1, G2, G4, G5, G7, G8, 8-R9, 11-R13, 19-R12, 27-R3 to 27-R6, 27-R10). |
| [#815](https://github.com/KKloudTarus/tauminus/issues/815) | Closed | Took the prod guard out of the first release (PR #818). |
| [#939](https://github.com/KKloudTarus/tauminus/issues/939) | Open | Describe the v0.1.0 release across the docs. |

