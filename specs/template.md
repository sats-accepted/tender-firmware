# Spec [NN]: [Component name]

Use UK spelling and sentence-case headings. Omit `## Open questions` when empty.

## Motivation

Why does this exist? What problem does it solve or what capability does it
unlock? State what was rejected and why under `Rejected:` — a decision whose
alternatives are unrecorded cannot be revisited, only re-argued.

## Behaviour

Observable behavioural contract. Describe what the system does, not how. Do not
repeat field-by-field prose copies of typed code, schemas, or tables already
owned by the codebase.

Use whatever format fits the component:

- **Rules**: "When X, the system must Y."
- **State transitions**: "A session in state S, upon event E, transitions to S'."
- **Invariants**: "At no point shall X be true while Y is true."
- **Protocols**: "Channel sends A, agent responds with B, channel acks with C."

If you cannot write a test for a statement, it is too vague.

## Failure modes

What can go wrong and what the system must do about it. Not implementation
details — observable recovery behaviour. Where money is involved, name who
holds the value after each failure and what is owed.

## Boundaries & constraints

What this component owns, what it does not own, what it assumes about its
environment, and where it interfaces with other components. Include hard
requirements that restrict the solution space: security properties, performance
bounds, resource limits, economics, and compatibility with existing components.

## External evidence

External and third-party facts this spec depends on that code cannot show:
hardware schematics and datasheets, pinned upstream or fork internals, protocol
quotes, and crate licence audits.

Group entries under `### <dependency>` headings. Record the claim, the date it
was checked, and the primary source. Overwrite entries in place when a pin or
fact changes; never add date-grouped diaries. Mark anything inferred rather
than measured as such.

Do not record summaries of our own tests, scripts, or internal modules here.
Line-specific hazards belong in 1-line code comments; dated run logs and
internal measurements belong in commit messages (hardware-measured third-party
facts themselves still belong here).

## Open questions

Unresolved decisions and genuine untested gaps. State what would settle each
one. Omit this heading completely when none remain.
