var session: [String: Any] = [kCGSessionOnConsoleKey as String:true, kCGSessionLoginDoneKey as String:true]
precondition(!locked(session))
session["CGSSessionScreenIsLocked"] = true
precondition(locked(session))
precondition(locked(nil))
precondition(locked([:]))
let view = "original/p"
let other = "other/p"
let wrong = "original/other"
try checkInput(view, current: view, expected: "", value: "", front: 2, active: 2)
try checkInput(view, current: view, expected: "notice", value: "notice", front: 2, active: 2)
for (now, value, active, reason): (String, String?, pid_t?, Block) in [
    (other, "notice", 2, .target), (wrong, "notice", 2, .target),
    (view, nil, 2, .draft), (view, "notice+edit", 2, .draft),
    (view, "notice", 3, .focus), (view, "notice", nil, .focus)
] {
    do {
        try checkInput(view, current: now, expected: "notice", value: value, front: 2, active: active)
        fatalError()
    } catch let failure as Block { precondition(failure == reason) }
}

func expectBlock(_ expected: Block, _ action: () throws -> Void) {
    do { try action(); fatalError("expected a blocked transaction") }
    catch let failure as Block { precondition(failure == expected) }
    catch { fatalError("unexpected error") }
}

session["CGSSessionScreenIsLocked"] = "indeterminate"
precondition(locked(session))
session["CGSSessionScreenIsLocked"] = false
try checkSession(parent: 9, currentParent: 9, workerGroup: 9, session: session, trusted: true)
try checkSession(parent: 9, currentParent: 9, workerGroup: 10, groupOwner: 10, session: session, trusted: true)
for (parent, group): (pid_t, pid_t) in [(1, 10), (9, 9)] {
    expectBlock(.uncertain) {
        try checkSession(parent: 9, currentParent: parent, workerGroup: group, groupOwner: 10,
                         session: session, trusted: true)
    }
}
expectBlock(.permission) {
    try checkSession(parent: 9, currentParent: 9, workerGroup: nil, session: session, trusted: false)
}
expectBlock(.locked) {
    try checkSession(parent: 9, currentParent: 9, workerGroup: nil, session: nil, trusted: true)
}
for (parent, group): (pid_t, pid_t) in [(1, 9), (9, 2)] {
    expectBlock(.uncertain) {
        try checkSession(parent: 9, currentParent: parent, workerGroup: group, session: session, trusted: true)
    }
}
expectBlock(.focus) { try checkFocus(nil, nil) }
let initialWindow = "original" as CFString
let nextWindow = "replacement" as CFString
try checkWindow(initialWindow, [initialWindow])
for windows: [CFTypeRef] in [[], [nextWindow], [initialWindow, nextWindow]] {
    expectBlock(.window) { try checkWindow(initialWindow, windows) }
}

var polls = 0
expectBlock(.uncertain) {
    let _: String = try waitFor(3, delay: 0, failure: .uncertain) { polls += 1; return nil }
}
precondition(polls == 3)
expectBlock(.locked) {
    let _: String = try waitFor(3, delay: 0, failure: .uncertain) { polls += 1; throw Block.locked }
}
precondition(polls == 4)

// Refusal, EOF and failure during the last read can never consume a click.
// Preserve a user's intervening edit, and any possibly submitted input.
func simulate(_ permit: String?, changed: Block? = nil, uncertain: Bool = false,
              expected: Block?, presses: Int, remaining: String) {
    var draft = ""
    var requests = 0
    var sent = 0
    var result: Block?
    do {
        try submitDraft(prepare: {
            draft = "notice"
            return "button"
        }, permit: {
            requests += 1
            if changed == .draft { draft += " + edit" }
            return permit
        }, validate: { button in
            precondition(button == "button")
            if let changed { throw changed }
        }, discard: {
            try checkInput(view, current: view, expected: "notice", value: draft, front: 2, active: 2)
            draft = ""
        }, press: { _ in
            sent += 1
            if uncertain { throw Block.uncertain }
        })
    } catch let error as Block { result = error }
    catch { fatalError("unexpected error") }
    precondition(requests == 1 && sent == presses && result == expected && draft == remaining)
}
for missing: String? in [nil, "", "ready", "press again"] {
    simulate(missing, expected: .uncertain, presses: 0, remaining: "")
}
for block: Block in [.approval, .stopped, .permission, .target, .uncertain, .busy, .window, .focus, .locked] {
    simulate("press", changed: block, expected: block, presses: 0, remaining: "")
}
simulate("press", changed: .draft, expected: .draft, presses: 0, remaining: "notice + edit")
simulate("press", uncertain: true, expected: .uncertain, presses: 1, remaining: "notice")
simulate("press", expected: nil, presses: 1, remaining: "notice")
expectBlock(.draft) {
    try submitDraft(prepare: { () -> String in throw Block.draft }, permit: { fatalError() },
        validate: { _ in fatalError() }, discard: {}, press: { _ in fatalError() })
}

var moves: [String] = []
func navigate(_ to: String, from: String) { moves.append(to) }
try visit(view, from: view, select: navigate, safeToLeave: { fatalError() }) {}
precondition(moves.isEmpty)
expectBlock(.account) {
    try visit(other, from: view, select: navigate, safeToLeave: {}) { throw Block.account }
}
precondition(moves == [other, view])
for reason: Block in [.draft, .focus, .target, .window, .locked] {
    moves = []
    try visit(other, from: view, select: navigate, safeToLeave: { throw reason }) {}
    precondition(moves == [other])
}
