// A short-lived transaction bound to one signed application and one window.
// This code never prompts for Accessibility access or activates a window.
import AppKit
import ApplicationServices
import Security

typealias Element = AXUIElement
enum Block: String, Error {
    case permission, window, focus, draft, identity, account, target, busy, uncertain
    case locked, stopped, approval
    case projectLink = "project_link"
}

func attribute(_ e: Element, _ key: String) -> CFTypeRef? {
    var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(e, key as CFString, &value) == .success else { return nil }
    return value
}
func string(_ e: Element, _ key: String) -> String {
    attribute(e, key) as? String ?? ""
}
func role(_ e: Element) -> String { string(e, "AXRole") }
func children(_ e: Element) -> [Element] { attribute(e, "AXChildren") as? [Element] ?? [] }
func find(_ e: Element, depth: Int = 0, where match: (Element, String) -> Bool) -> [Element] {
    let kind = role(e)
    if match(e, kind) { return [e] }
    if depth > 20 || ["AXStaticText", "AXButton", "AXLink", "AXComboBox", "AXTable"].contains(kind) { return [] }
    return children(e).flatMap { find($0, depth: depth + 1, where: match) }
}
func one<T>(_ list: [T], _ why: Block) throws -> T {
    guard list.count == 1 else { throw why }
    return list[0]
}
func locked(_ session: [String: Any]?) -> Bool {
    guard let session, session[kCGSessionOnConsoleKey as String] as? Bool == true,
        session[kCGSessionLoginDoneKey as String] as? Bool == true
    else { return true }
    guard let flag = session["CGSSessionScreenIsLocked"] else { return false }
    return flag as? Bool != false
}

func checkSession(parent: pid_t, currentParent: pid_t, workerGroup: pid_t?, groupOwner: pid_t? = nil,
                  session: [String: Any]?, trusted: Bool) throws {
    guard parent > 1, currentParent == parent, workerGroup == nil || workerGroup == (groupOwner ?? parent)
    else { throw Block.uncertain }
    if locked(session) { throw Block.locked }
    guard trusted else { throw Block.permission }
}

func stillAttached(_ parent: pid_t, worker: Bool = false, ownGroup: Bool = false) throws {
    try checkSession(parent: parent, currentParent: getppid(), workerGroup: worker ? getpgrp() : nil,
        groupOwner: ownGroup ? getpid() : nil,
        session: CGSessionCopyCurrentDictionary() as? [String: Any], trusted: AXIsProcessTrusted())
}

func authentic(_ pid: pid_t, _ identifier: String, team: String) -> Bool {
    var ref: SecCode?
    var rule: SecRequirement?
    let flags = SecCSFlags(rawValue: 0)
    let policy =
        "anchor apple generic and identifier \"\(identifier)\" and certificate leaf[subject.OU] = \"\(team)\""
    guard
        SecCodeCopyGuestWithAttributes(nil, [kSecGuestAttributePid: pid] as CFDictionary, flags, &ref)
            == errSecSuccess, let ref,
        SecRequirementCreateWithString(policy as CFString, flags, &rule) == errSecSuccess, let rule
    else { return false }
    return SecCodeCheckValidity(ref, flags, rule) == errSecSuccess
}

func checkFocus(_ front: pid_t?, _ active: pid_t?) throws {
    guard let front, front == active else { throw Block.focus }
}

func checkWindow(_ expected: CFTypeRef, _ windows: [CFTypeRef]) throws {
    guard CFEqual(expected, try one(windows, .window)) else { throw Block.window }
}

// Each poll is a fresh read. Stop immediately on a change of identity,
// permission or focus. The parent also bounds the entire helper lifetime.
func waitFor<T>(_ attempts: Int, delay: useconds_t, failure: Block,
                read: () throws -> T?) throws -> T {
    for _ in 0..<attempts {
        usleep(delay)
        if let result = try read() { return result }
    }
    throw failure
}

struct TrustedWindow {
    private let app: Element
    private let win: Element
    private let parent: pid_t
    private let ownGroup: Bool
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
    let pid: pid_t

    init(pid: pid_t, parent: pid_t, identifier: String, team: String, ownGroup: Bool = false) throws {
        self.parent = parent
        self.ownGroup = ownGroup
        // A direct CLI operation creates an isolated Swift process group.
        // A daemon worker owns the group of its child as before.
        try stillAttached(parent, worker: ownGroup, ownGroup: ownGroup)
        let hosts = NSRunningApplication.runningApplications(withBundleIdentifier: identifier)
        guard pid > 1, hosts.count == 1, hosts[0].processIdentifier == pid,
            authentic(pid, identifier, team: team)
        else { throw Block.identity }
        self.pid = pid
        app = AXUIElementCreateApplication(pid)
        guard AXUIElementSetMessagingTimeout(app, 1.5) == .success else { throw Block.window }
        win = try one(attribute(app, "AXWindows") as? [Element] ?? [], .window)
    }

    @discardableResult
    func checked(worker: Bool = false) throws -> Element {
        try stillAttached(parent, worker: worker || ownGroup, ownGroup: ownGroup)
        try checkWindow(win, attribute(app, "AXWindows") as? [Element] ?? [])
        try checkFocus(front, NSWorkspace.shared.frontmostApplication?.processIdentifier)
        return win
    }

    func press(_ button: Element, _ why: Block, worker: Bool = false) throws {
        try checked(worker: worker)
        guard AXUIElementPerformAction(button, "AXPress" as CFString) == .success else { throw why }
    }
}

// The application verifies the address and draft again before navigating
// back. If the user intervened, leave the current view untouched.
func visit<Address: Equatable, Result>(_ target: Address, from original: Address,
    select: (Address, Address) throws -> Void, safeToLeave: () throws -> Void,
    work: () throws -> Result) throws -> Result {
    if original == target { return try work() }
    try select(target, original)
    defer {
        if (try? safeToLeave()) != nil { try? select(original, target) }
    }
    return try work()
}
