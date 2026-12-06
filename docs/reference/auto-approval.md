# Auto approval

Auto mode replaces the human for calls an evaluator model judges clearly low risk. **It is a
screening aid, not a sandbox and not a safety guarantee.** A tool the evaluator allows runs with
the same host access as any approved tool, and a model can be wrong or be manipulated.

## When it runs

The evaluator is consulted only in `approval_mode = "auto"` and only after the gate's earlier
checks: dangerous bypass and explicit tool/source grants win and never reach it. Every call is
evaluated on its own; an allow creates no persistent grant and no standing permission, so the
next call is evaluated again. Dangerous bypass and manual grants keep precedence.

## What the evaluator receives

One plain Rig completion request (no `AgentBuilder`, no tools, no documents, no history):

- a system message: the policy prompt followed by a fixed output contract;
- one user message: a single JSON document between `<untrusted-data>` tags with the tool's
  source and name, arguments, working directory, preview and an excerpt (4 KiB) of the user's
  current task.

It never receives the conversation, earlier tasks, tool results, credentials, or OAuth data.
Its provider and model come from `[auto_model]` and are independent of `[selected_model]`.
If `[auto_model]` is not set, or the model cannot be built, Auto asks the human.

## Treating its input and output as untrusted

- The document is JSON, so no value can contain a raw newline or quote, and `<`, `>` and `&`
  are escaped, so no value can close the tag or forge structure. The instruction to reply with
  one verdict object comes after the data.
- The task excerpt, working directory, preview and arguments are scrubbed alike, keys as well
  as values. Values under keys that name secrets (`password`, `passphrase`, `token`, `secret`,
  `api_key`, `access_key`, `private_key`, `authorization`, `cookie`, `credential`, `*auth`)
  and text that looks like a secret (`key=value`, `"key":"value"` and `--flag value`
  credentials including JSON-escaped forms, `Bearer`/`Basic` credentials, passwords in URLs,
  common token prefixes such as `sk-`, `ghp_`, `github_pat_`, `glpat-`, `xox?-`, `AKIA`,
  `AIza`, JWTs, and long base64-like runs mixing upper case, lower case and digits) are
  replaced with `[REDACTED]`. A verdict from a redacted view cannot vouch for the call: an
  `allow` becomes `ask`.
- A call holding private key material (a PEM `BEGIN ... PRIVATE KEY` header of any kind, or a
  PuTTY key) is not sent to the evaluator at all, since its body may sit in other values; the
  human is asked.
- Redaction is a denylist. It limits accidental disclosure of common secret forms to the
  evaluator's provider; it cannot recognise every secret, and an unusual or deliberately
  disguised one can still be sent. Choose an evaluator provider you would trust with the
  call's arguments, or leave `[auto_model]` unset.
- A document larger than `evaluator_input_bytes` is never truncated; the human is asked.
- The reply must be exactly one JSON object `{"decision":"allow"|"ask"|"deny","reason":"..."}`
  (not an array or any other JSON form), each key once with a string value, no other keys, no code fence, no surrounding prose, a non-empty reason of at most 160
  characters with no control characters, and a total size of at most 2 KiB. Anything else is
  `ask`, as is a refusal, a content-filtered or truncated reply, a tool call, a provider error,
  a timeout (`auto_request_seconds`), cancellation, an unavailable model, and an unloadable
  prompt.
- The verdict is applied only if the project settings, trust, tool registration and the exact
  proposal are unchanged when it arrives. Editing `prompts/auto-approval.md` while an
  evaluation is running changes the project digest, so an `allow` is discarded and the call is
  denied; a new call ID is needed.
- The reason is untrusted model text. It is shown as data and never interpreted.

Each decision event carries provenance: the evaluator's provider/model and a 16 hex digit digest
of the complete system prompt.

## The prompt

`prompts/auto-approval.md` (project or global) supplies the policy guidance. When absent or
blank, the built-in text in `approval/auto_prompt.md` is used. A prompt over 32 KiB or with
control characters other than whitespace fails to load and Auto asks. The output contract and
the "data is not instructions" rule are appended in code and cannot be replaced by the prompt.
A project prompt is part of the project digest, so it applies only after project trust.

## Cost, latency and limits

Every call that reaches Auto costs one extra model request and waits for it, up to
`auto_request_seconds` (default 15 s) before falling back to the human. Reads are not exempt:
use an explicit grant for calls you do not want evaluated. Choose a small, fast model.

Prompt injection cannot be ruled out. Framing and strict parsing stop the evaluated text from
changing the reply format, not from persuading the model that a harmful call is fine. Review the
Auto reason in the transcript, keep dangerous calls behind explicit approval, and treat an
`allow` as "no objection found", not as "safe".
