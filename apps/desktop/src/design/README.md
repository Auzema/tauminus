# Desktop design guides

Start with the question you need to answer. Update its canonical guide and
link to the rule from other guides.

| Question                              | Where to look                                                                                                                                                                                                                               |
| ------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| How should the UI look and behave?    | [Design standard](../../../../docs/design.md) for foundations and shared interactions. Link to [tokens](tokens.css) for values.                                                                                                             |
| Which component should I change?      | [Control map](../../../../docs/design-controls.md) for ownership, public contracts, composition, dependency direction and feature boundaries. See the [generated inventory](../../../../docs/component-inventory.md) for callers and tests. |
| How do I change and verify a feature? | [Tasks](../../../../docs/desktop-tasks.md) for short examples with production callers and checks.                                                                                                                                           |
| How do I review it?                   | [Review checklist](../../../../docs/desktop-review.md) for repeatable checks and [ADRs](../../../../docs/adr/) for decisions. Keep completed reviews, run logs and migration progress on the issue or PR.                                   |

Lead with the task and a short answer. Point to the owner and source,
give the rule or steps, add a small example when useful and explain how
to verify the result. Skip irrelevant sections. For a component, explain
when to reuse it, supported states and interactions, and where feature
behavior starts.
