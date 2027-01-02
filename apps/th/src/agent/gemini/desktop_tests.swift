func assertReceipt(_ rows:[String],_ matches:Set<Int>,_ expected:String, failures:Set<Int> = []) throws {
    let result = try receipt(headings:rows, failedButton:failures.contains){ matches.contains($0) }
    precondition(result == expected)
}
let done = ["You said","","Agent said"]
let live = ["You said","","Agent working"]
let manual = "th agent register --invitation 5c967968-6489-45c8-9403-7fb7492671d9"
for input in [manual, manual + " --json", ". ./env && ./bin/" + manual,
              "HOME=/private/qa " + manual + " --json"] {
    precondition(attendedInput(input, manual))
}
for input in ["fake-" + manual, "other" + manual, manual + " --team anyone",
              manual + " --json --json", manual + " && echo ok", manual + " " + manual,
              "request\n" + manual, manual + "\n", String(manual.dropLast())] {
    precondition(!attendedInput(input, manual))
}
try assertReceipt(done+live,[1],"completed")
try assertReceipt(done+live,[4],"running")
// A normal live input can arrive in an old conversation. The bootstrap
// reference must be the first and only native user turn in a fresh root.
for (rows, index, expected) in [
    (live, 1, "running"), (done, 1, "completed"), (live, 0, "unknown"),
    (["Conversation Log", ""]+live, 3, "running"),
    (["Conversation Log", "Agent said"]+live, 3, "unknown"),
    (done+live, 4, "unknown"), (done+live, 1, "unknown")
] {
    let actual = try receipt(headings:rows, failedButton:{_ in false}, firstOnly:true) { $0 == index }
    precondition(actual == expected)
}
try assertReceipt(live+done,[1],"unknown")
try assertReceipt(done+done,[1,4],"unknown")
try assertReceipt(done+live,[],"busy")
try assertReceipt(["You said",""],[],"unknown")
try assertReceipt(done+done,[],"absent")
try assertReceipt(["You said","",""],[1],"unknown")
let errorTitle = "Error Unknown: Agent execution terminated due to error."
precondition(nativeFailureButton("AXButton", errorTitle))
precondition(nativeFailureButton("AXButton", errorTitle + " \t\n"))
precondition(!nativeFailureButton("AXStaticText", errorTitle))
precondition(!nativeFailureButton("AXButton", " " + errorTitle))
precondition(!nativeFailureButton("AXButton", errorTitle + " quoted"))
// Input, time controls, Agent said, error button, error ID group.
let failed = ["You said", "", "", "", "Agent said", "", ""]
try assertReceipt(failed, [1], "unknown", failures:[5])
try assertReceipt(failed, [1], "completed", failures:[6])
try assertReceipt(failed, [], "absent", failures:[5])
try assertReceipt(failed + done, [1], "unknown", failures:[5])
try assertReceipt(failed + done, [8], "completed", failures:[5])
try assertReceipt(done + failed, [1], "completed", failures:[8])
try assertReceipt(failed + ["Agent stopped"], [1], "stopped", failures:[5])
try assertReceipt(failed + ["Approval required"], [1], "approval", failures:[5])
let cancelled = "User cancelled agent execution."
precondition(nativeCancellation(cancelled, surrounded:true))
precondition(!nativeCancellation(cancelled, surrounded:false))
precondition(!nativeCancellation("Quoted: " + cancelled, surrounded:true))
let interrupted = done + ["", "Agent stopped", ""]
try assertReceipt(interrupted, [1], "stopped")
try assertReceipt(interrupted + done, [1], "stopped")
try assertReceipt(interrupted + done, [7], "completed")
let stop = live + ["Agent stopped"]
let approval = live + ["Approval required"]
try assertReceipt(stop, [1], "stopped")
try assertReceipt(approval, [1], "approval")
try assertReceipt(done + stop, [1], "completed")
try assertReceipt(approval + done, [1], "approval")
try assertReceipt(stop + done, [1,5], "unknown")
try assertReceipt(done + ["Agent interrupted"], [1], "stopped")
try assertReceipt(done + ["a quoted Agent stopped"], [1], "completed")
do { try assertReceipt(stop, [], "unreachable"); fatalError() } catch Block.stopped { }
do { try assertReceipt(approval, [], "unreachable"); fatalError() } catch Block.approval { }
precondition(needsApproval(["Allow once", "Deny"]))
precondition(!needsApproval(["Allow"]))
try requireIdle("absent")
for (state, block): (String, Block) in [
    ("unknown", .uncertain), ("running", .uncertain), ("completed", .uncertain),
    ("approval", .approval), ("stopped", .stopped), ("busy", .busy)
] {
    expectBlock(block) { try requireIdle(state) }
}
let target = Address(thread: "original", project: "p")
let projectID = "17bccb7d-34af-4241-a42b-f5bd2de35987"
let threadID = "e3c2b413-a216-495e-8957-47073e1bac66"
let home = "http://127.0.0.1:12345/?project=" + projectID
let root = try Address(url: URLComponents(string: home), allowRoot: true)
precondition(root == Address(thread: "", project: projectID))
expectBlock(.target) { _ = try Address(url: URLComponents(string: home)) }
for invalid in [home + "&tab=1", home + "&project=" + threadID, home + "&extra=1",
                home + "#attached", "http://localhost/?project=" + projectID,
                "http://127.0.0.1/?project=none", "http://127.0.0.1/"] {
    expectBlock(.target) { _ = try Address(url: URLComponents(string: invalid), allowRoot: true) }
}
let opened = try Address(url: URLComponents(string: "http://127.0.0.1:12345/c/" + threadID + "?project=" + projectID))
precondition(opened == Address(thread: threadID, project: projectID))
let anchor = Address(thread: "prior", project: projectID)
let original = Address(thread: "selected", project: projectID)
try freshRoot(opened, anchor: anchor, original: original)
for changed in [anchor, original, root, Address(thread: threadID, project: "other")] {
    expectBlock(.uncertain) { try freshRoot(changed, anchor: anchor, original: original) }
}
for changed in [Address(thread: "other", project: "p"), Address(thread: "original", project: "other")] {
    expectBlock(.target) {
        try checkInput(target, current: changed, expected: "notice", value: "notice", front: 2, active: 2)
    }
}

func checkOrigin(_ rows: [String], _ text: String?) throws -> String {
    try autopilotOrigin(rows, failedButton: { _ in false }, input: { _ in text })
}
let ordinary = try checkOrigin(live, "Private project instruction")
let unchanged = try checkOrigin(live + [""], "Private project instruction")
let changed = try checkOrigin(live, "Different request")
let later = try checkOrigin(done + live, "Private project instruction")
precondition(ordinary.hasPrefix("ordinary:") && ordinary.count == 124)
precondition(ordinary == unchanged && changed != ordinary && later != ordinary)
let userReply = try autopilotOrigin(done + live, failedButton: { _ in false }) {
    $0 == 1 ? "Private project instruction" : "Use a dash"
}
let proof = userReply.split(separator: ":")
let replyDigest = SHA256.hash(data: Data("Use a dash".utf8)).map { String(format: "%02x", $0) }.joined()
precondition(proof.count == 4 && proof[2] == ordinary.split(separator: ":")[1])
precondition(proof[3] == replyDigest && !userReply.contains("Private"))
let interruptedOrigin = try checkOrigin(interrupted + live, "Use a dash")
precondition(interruptedOrigin.split(separator: ":")[2] == "-")
for kind in ["Question", "Reply"] {
    let body = "[th] local " + kind + " " + threadID + " (attempt " + projectID + ")"
    let origin = try checkOrigin(live, body)
    let fingerprint = SHA256.hash(data: Data(body.utf8)).map { String(format:"%02x", $0) }.joined()
    precondition(origin == "peer:" + threadID + ":" + fingerprint)
    expectBlock(.identity) { _ = try checkOrigin(done + live, body) }
}
for text: String? in [nil, "", " ", "[th]", " [th] malformed", "[th] local Reply bad x",
    "[th] team Question " + threadID + " text", "[th] local Notice " + threadID + " text"] {
    expectBlock(.identity) { _ = try checkOrigin(live, text) }
}
expectBlock(.identity) { _ = try checkOrigin(done, "private") }
expectBlock(.approval) { _ = try checkOrigin(approval, "private") }
expectBlock(.stopped) { _ = try checkOrigin(stop, "private") }
