# Review a change with peers

The optional [peer-review Skill](../skills/peer-review/SKILL.md) helps people or coding agents test a disputed explanation and turn a finding into a reusable regression check. ChatGPT Desktop, Gemini Desktop and Claude Desktop can each lead a review with the same evidence and sharing rules.

## Use it independently

Read the Skill from a trusted checkout. A member who wants workspace discovery can place the reviewed package in an unused `.agents/skills/peer-review/` directory with permission. From that workspace, run `th doctor --skill peer-review` to inspect the source and prerequisites. The package uses Python 3.9+ on macOS or Linux. It needs no account, conversation history, daemon or network. A [registered conversation](agents.md) is one way to ask another peer for evidence.

## Relay one read-only review

When a peer can discuss evidence but cannot receive a verified message, use the [manual exchange procedure](../skills/peer-review/SKILL.md#relay-one-read-only-review) for a separately approved question. The helper records one explicit request and one answer, refusal or cancellation in a private directory. It checks the revision, recipient label and request digest. It cannot authenticate a desktop, cancel work in another system or approve an action.

Use a trusted operator-controlled directory with mode 0700. Keep the parent and all path components under your control. Protect the records from changes by other processes under your account. A crash after recording can leave an unreferenced temporary file. Inspect the original ID before continuing. Resolve any uncertain external effects independently.

## Resolve a disagreement

Suppose a service omits the price in a saved result. One explanation is a display error, another is that saving the result dropped the field. Compare the same synthetic record before storage, after retrieval and on display. Keep a valid zero-price record as a control. An authorized peer can fix the faulty boundary while the reviewer exercises an independent input. If the product does not specify how to show an originally absent price, leave that behavior unchanged and ask the person to choose. Preserve progress on unrelated checks.

When the change is ready, select the relevant source, test files and reusable method. Compare them in the two checkouts using the [candidate example](../skills/peer-review/SKILL.md#compare-a-reusable-candidate). The ID binds the author label, selected relative paths, contents, executable flags and expectations. Obtain it separately from the reviewed handoff. Files outside the selection, Git ancestry, execution identity and test results need separate verification. Use a stable copy for each replay. An intervening change that was later reverted cannot be detected from two snapshots.

After the owner decides, verify the combined change and its ordinary controls again. Before any [team publication](getting-started.md#share-a-tested-change), inspect exactly what would be shared and obtain the member's confirmation. The comparison command cannot approve a publication.

## Check the helper

From a source checkout, run the isolated regression suite.

```sh
python3 -IB -m unittest discover -s skills/peer-review/tests
```

The suite uses disposable copies and synthetic data. It checks all six manual routes, cancellation, expiry, stale replies, unresolved decisions, conflicting observations, missing cases, tampering, mode and content drift, and unsafe paths. No candidate program runs.
