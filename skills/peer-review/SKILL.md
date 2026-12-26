---
name: peer-review
description: Work with an independent peer on a code change or reusable lesson. Test competing explanations, compare a selected implementation and its checks across copies, preserve unaffected progress and identify choices for a person. Use for joint coding, cross-review and independent replay.
metadata:
  th-tools: python3
  th-files: scripts/review.py
---

# Peer review

ChatGPT and Gemini Desktop are equal peers. Either can lead, implement, challenge a premise, ask a follow-up, decline or deliver. Choose responsibilities for the task. A conversation, test result or review grants no authority. For a simple question, use the project's existing evidence directly.

## Work on the same question

Start from the goal, project contract, revision, permitted changes and prior effects. When both participants can edit, separate their work by checkout or agreed files. A review-only participant stays read-only even in a writable folder. A change of roles requires authorization.

- For a technical disagreement, look for a small input where the explanations predict different outcomes. Run the authorized checks independently. Compare on the same revision and inputs. Use the result to rule out an explanation, or say what is still unknown.
- For an unresolved product choice, authority gap or material cost, pause that part. Give the responsible person the evidence, options, impact and recommendation. Continue independent work. Reuse the answer within its stated scope.
- The delivering peer checks the combined change, including any interaction between separately passing parts. Recheck a normal control and the original failure. Record the decision, applicable revision, evidence and unresolved effects in the project's existing records when allowed.

If using Team Harness messaging, check both `data.current_input` and `data.authorized` in `th agent status REQUEST_ID --json` in the receiving conversation before acting on an automatic delivery. Keep the original request and return address. A fresh session can also work from authorized project files alone.

## Compare a reusable candidate

Keep the smallest useful method, explanation and regression check in their normal project locations. Prefer a synthetic example. Leave credentials, private notes, conversations and raw logs out. The other peer should be able to reproduce the result from approved materials alone.

For separate copies or a changed revision, use the optional [comparison script](scripts/review.py) with Python 3.9+ on macOS or Linux. It reads selected files and prints JSON. It never runs the candidate, copies files, writes a receipt, contacts a peer or publishes. Review the selected paths and files first.

Use the absolute directory containing this `SKILL.md` as `SKILL_DIR`. Run from the task directory. Set `PROJECT` to the local project root and `RECORD` to a new private file outside the selected files. This example uses `lead` and `peer` as local labels. Adjust the files and checks to the task.

```sh
# Only when writing the private record is authorized. Refuse an existing file.
( set -C
  python3 -IB "$SKILL_DIR/scripts/review.py" propose --root "$PROJECT" --by lead \
    --expect missing=unavailable --expect zero=0 -- pricing.py test_pricing.py > "$RECORD"
)
```

After success, communicate the candidate's `id` via a verified handoff along with the approved goal, revision, scope and reproduction method. The JSON contains file names, fingerprints, a participant label and expected observations. Protect it like any other project material. Review-only participants can use an owner's approved record without writing anything.

At the other checkout, set `PROJECT` and `RECORD` to that participant's local inputs. Set `ID` to the digest from the verified handoff. Name only independently approved files.

```sh
python3 -IB "$SKILL_DIR/scripts/review.py" check --root "$PROJECT" \
  --candidate "$RECORD" --id "$ID" -- pricing.py test_pricing.py
```

On `current`, inspect the implementation and tests. Independently reproduce the behavior with authorized tools, including a counterexample or control. Supply actual observations to `review`. Omit unavailable checks. Add `--decision TOPIC` for each unresolved human choice.

```sh
python3 -IB "$SKILL_DIR/scripts/review.py" review --root "$PROJECT" --by peer \
  --candidate "$RECORD" --id "$ID" --observe missing=unavailable --observe zero=0 \
  -- pricing.py test_pricing.py
```

`matched` means the selected files and reported observations agree. Check the actual evidence and the combined result before relying on that comparison. Distinct labels help catch accidental self-review. They do not authenticate a person, prove independent execution or approve a change.

- Exit 1 preserves mismatches, missing cases and pending decisions for unchanged inputs. Address the affected items. If files changed, check scope and request a new candidate before repeating any work.
- Exit 2 indicates invalid arguments or blocked inputs. Verify the independently supplied ID, file selection and local access. Never expand access to satisfy a candidate.
- Use short non-sensitive labels and observations of 1–64 letters, digits, dots, underscores or hyphens. The selection is bounded to 128 regular files and 64 MiB total, up to 128 expected cases and a 256 KiB JSON record. Selected paths must be relative, with no links, traversal or private `.local`, `.git` or `.env` entries.

A local candidate from either peer follows the same sharing rules. Review the exact diff, scope, references and test evidence. Check the team's preview and obtain the person's confirmation before publishing. Keep private comparison records out of the selection.
