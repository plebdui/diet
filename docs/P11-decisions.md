# P11.3–P11.5 — decisions

## P11.3 compressed tool results: not built
Measured on a 234-line file (tokenizer): plain text 2,442 tokens; with the proposed header 2,457 (+0.6%); as a JSON wrapper 2,615 (+7%). Our tool results are already plain text, so the 60% target (against verbose JSON) has no JSON to remove, and file content dominates the count. A header adds tokens.

## P11.4 integration: partly moot
- The tool-call grammar (DIET_TOOLGRAMMAR=1) guarantees calls are well-formed, so the "3 malformed calls, switch to verbose" fallback has nothing to trigger on. Not built.
- A MODE field in the card: not needed while grammar mode is off by default.
- The NEXT line is already in the card (P9.1).

## P11.5 measurement
- Grammar mode vs native, same three-file task: 161 → 124 tokens per task (−23%), 45 → 21 per call (−53%). The to-do's target of ≥70% response reduction is not met.
- Grammar mode is available as an option (DIET_TOOLGRAMMAR=1). It stays off by default until the grammar's answer quality is tested on a wider set of tasks.
