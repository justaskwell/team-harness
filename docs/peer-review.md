# Compare work from two peers

The optional [peer-review Skill](../skills/peer-review/SKILL.md) helps two people or coding agents test a disputed explanation and turn a finding into a reusable regression check. ChatGPT and Gemini Desktop can exchange responsibilities. Both use the same evidence and sharing rules.

## Use it independently

Read the Skill from a trusted checkout. A member who wants workspace discovery can place the reviewed package in an unused `.agents/skills/peer-review/` directory with permission. From that workspace, run `th doctor --skill peer-review` to inspect the source and prerequisites. The package uses Python 3.9+ on macOS or Linux. It needs no account, conversation history, daemon or network. A [registered conversation](agents.md) is one way to ask another peer for evidence.

## Resolve a disagreement

Suppose a service omits the price in a saved result. One explanation is a display error, another is that saving the result dropped the field. Compare the same synthetic record before storage, after retrieval and on display. Keep a valid zero-price record as a control. An authorized peer can fix the faulty boundary while the reviewer exercises an independent input. If the product does not specify how to show an originally absent price, leave that behavior unchanged and ask the person to choose. Preserve progress on unrelated checks.

When the change is ready, select the relevant source, test files and reusable method. Compare them in the two checkouts using the [candidate example](../skills/peer-review/SKILL.md#compare-a-reusable-candidate). The ID binds the author label, selected relative paths, contents, executable flags and expectations. Obtain it separately from the reviewed handoff. Files outside the selection, Git ancestry, execution identity and test results need separate verification. Use a stable copy for each replay. An intervening change that was later reverted cannot be detected from two snapshots.

After the owner decides, verify the combined change and its ordinary controls again. Before any [team publication](getting-started.md#share-a-tested-change), inspect exactly what would be shared and obtain the member's confirmation. The comparison command cannot approve a publication.

## Check the helper

From a source checkout, run the isolated regression suite.

```sh
python3 -IB skills/peer-review/tests/test_review.py
```

The suite uses disposable copies and synthetic data. It checks both directions, unresolved decisions, conflicting observations, missing cases, tampering, mode and content drift, and unsafe paths. No candidate program runs.
