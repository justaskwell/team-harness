func assertReceipt(_ rows:[String],_ matches:Set<Int>,_ expected:String, failures:Set<Int> = []) throws {
    let result = try receipt(headings:rows, failedButton:failures.contains){ matches.contains($0) }
    precondition(result == expected)
}
let done = ["You said","","Agent said"]
let live = ["You said","","Agent working"]
try assertReceipt(done+live,[1],"completed")
try assertReceipt(done+live,[4],"running")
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
for changed in [Address(thread: "other", project: "p"), Address(thread: "original", project: "other")] {
    expectBlock(.target) {
        try checkInput(target, current: changed, expected: "notice", value: "notice", front: 2, active: 2)
    }
}
