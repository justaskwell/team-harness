// A single, short-lived accessibility transaction. Only fixed notifications
// go through the composer. Neither peer content nor account text leaves here.
import AppKit
import ApplicationServices
import CryptoKit
import Security

typealias Element = AXUIElement
enum Block: String, Error {
    case permission, window, focus, draft, identity, account, target, busy, uncertain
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
func route(_ e: Element) -> URLComponents? {
    guard let url = attribute(e, "AXURL") as? URL else { return nil }
    return URLComponents(url: url, resolvingAgainstBaseURL: false)
}
func find(_ e: Element, depth: Int = 0, where match: (Element, String) -> Bool) -> [Element] {
    let kind = role(e)
    if match(e, kind) { return [e] }
    if depth > 20 || ["AXStaticText", "AXButton", "AXLink", "AXComboBox", "AXTable"].contains(kind) { return [] }
    return children(e).flatMap { find($0, depth: depth + 1, where: match) }
}
func one(_ list: [Element], _ why: Block) throws -> Element {
    guard list.count == 1 else { throw why }
    return list[0]
}
func press(_ button: Element, _ why: Block) throws {
    guard AXUIElementPerformAction(button, "AXPress" as CFString) == .success else { throw why }
}

func authentic(_ pid: pid_t, _ identifier: String) -> Bool {
    var ref: SecCode?
    var rule: SecRequirement?
    let flags = SecCSFlags(rawValue: 0)
    let policy =
        "anchor apple generic and identifier \"\(identifier)\" and certificate leaf[subject.OU] = \"EQHXZ8M8AV\""
    guard
        SecCodeCopyGuestWithAttributes(nil, [kSecGuestAttributePid: pid] as CFDictionary, flags, &ref)
            == errSecSuccess, let ref,
        SecRequirementCreateWithString(policy as CFString, flags, &rule) == errSecSuccess, let rule
    else { return false }
    return SecCodeCheckValidity(ref, flags, rule) == errSecSuccess
}

struct Address: Equatable {
    let thread: String
    let project: String
    init(_ element: Element) throws {
        guard let u = route(element), u.host == "127.0.0.1", u.path.hasPrefix("/c/"),
            UUID(uuidString: String(u.path.dropFirst(3))) != nil,
            !(u.queryItems ?? []).contains(where: { $0.name == "tab" }),
            let project = u.queryItems?.first(where: { $0.name == "project" })?.value,
            UUID(uuidString: project) != nil
        else { throw Block.target }
        thread = String(u.path.dropFirst(3))
        self.project = project
    }
    init(thread: String, project: String) {
        self.thread = thread
        self.project = project
    }
}

// An earlier exact receipt can establish completion, never a live instruction.
// Reject ambiguous duplicates rather than attributing a copied input to a turn.
func receipt(headings: [String], matches: (Int) -> Bool) throws -> String {
    let asks = headings.indices.filter { headings[$0] == "You said" }
    guard let last = asks.last, last + 1 < headings.count else { throw Block.target }
    var matched: String?
    for (n, i) in asks.enumerated() {
        let end = n + 1 < asks.count ? asks[n + 1] : headings.count
        guard i + 1 < end else { throw Block.target }
        guard matches(i + 1) else { continue }
        if matched != nil { return "unknown" }
        let results = headings[(i + 2)..<end]
        if results.contains("Agent working") {
            matched = i == last ? "running" : "unknown"
        } else {
            matched = results.contains("Agent said") ? "completed" : "unknown"
        }
    }
    if let matched { return matched }
    let active = headings[(last + 2)...]
    if active.contains("Agent working") { return "busy" }
    return active.contains("Agent said") ? "absent" : "unknown"
}

struct Desktop {
    let app: Element
    let win: Element
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
    let pid: pid_t

    init(_ pid: pid_t) throws {
        guard AXIsProcessTrusted() else { throw Block.permission }
        let hosts = NSRunningApplication.runningApplications(withBundleIdentifier: "com.google.GeminiMacOS")
        guard hosts.count == 1, hosts[0].processIdentifier == pid,
            authentic(pid, "com.google.GeminiMacOS")
        else { throw Block.identity }
        self.pid = pid
        app = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app, 1.5)
        win = try one(attribute(app, "AXWindows") as? [Element] ?? [], .window)
    }

    func page() throws -> Element {
        guard let front, front == NSWorkspace.shared.frontmostApplication?.processIdentifier else {
            throw Block.focus
        }
        guard let windows = attribute(app, "AXWindows") as? [Element], windows.count == 1,
            CFEqual(windows[0], win), !children(win).contains(where: { role($0) == "AXSheet" })
        else { throw Block.window }
        return try one(find(win) { _, kind in kind == "AXWebArea" }, .window)
    }

    func composer(_ expected: Address, text: String = "") throws -> Element {
        let p = try page()
        guard try Address(p) == expected else { throw Block.target }
        let box = try one(
            find(p) { _, kind in ["AXTextArea", "AXTextField", "AXComboBox"].contains(kind) }, .draft)
        guard role(box) == "AXComboBox", string(box, "AXDescription") == "Message input",
            attribute(box, "AXValue") as? String == text
        else { throw Block.draft }
        return box
    }

    func account(_ current: Address) throws -> String {
        _ = try composer(current)
        guard let sidebar = children(try page()).first else { throw Block.account }
        let button = try one(
            find(sidebar) { e, k in k == "AXButton" && string(e, "AXTitle") == "Settings" }, .account)
        guard !children(try page()).isEmpty, try Address(page()) == current else { throw Block.focus }
        try press(button, .account)
        for _ in 0..<15 {
            usleep(80000)
            let p = try page()
            guard try Address(p) == current else { throw Block.focus }
            guard let outer = children(p).first,
                let panel = children(outer).first(where: {
                    role($0) == "AXGroup"
                        && [string($0, "AXDescription"), string($0, "AXTitle")].contains("Settings")
                })
            else { continue }
            let items = children(panel)
            let close = try one(
                items.filter { role($0) == "AXButton" && string($0, "AXTitle") == "Close" }, .account)
            let labels = items.indices.compactMap { i -> String? in
                guard i > 0, i + 1 < items.count, string(items[i - 1], "AXTitle") == "Give Feedback",
                    role(items[i]) == "AXButton", role(items[i + 1]) == "AXHeading"
                else { return nil }
                return string(items[i], "AXTitle")
            }
            guard try Address(page()) == current else { throw Block.focus }
            try press(close, .account)
            usleep(180000)
            guard labels.count == 1 else { throw Block.account }
            let emails = labels[0].split(whereSeparator: { $0.isWhitespace }).filter { $0.contains("@") }
            guard emails.count == 1, emails[0].contains(".") else { throw Block.account }
            _ = try composer(current)
            return SHA256.hash(data: Data(emails[0].lowercased().utf8)).map { String(format: "%02x", $0) }.joined()
        }
        throw Block.account
    }

    func link(_ to: Address) throws -> Element {
        guard let sidebar = children(try page()).first else { throw Block.target }
        return try one(
            find(sidebar) { e, k in
                k == "AXLink" && route(e)?.path == "/c/" + to.thread
            }, .target)
    }

    func select(_ to: Address, from: Address) throws {
        let next = try link(to)
        _ = try composer(from)
        try press(next, .target)
        for _ in 0..<30 {
            usleep(100000)
            let now = try Address(page())
            if now == to {
                _ = try composer(to)
                return
            }
            if now != from { throw Block.focus }
        }
        throw Block.target
    }

    // Inspect the native transcript headings, never matching phrases in the
    // agent's answer, a tool output or a quoted notification.
    func state(_ target: Address, _ notice: String) throws -> String {
        let p = try page()
        guard try Address(p) == target else { throw Block.target }
        let pane = try one(
            children(p).filter { e in
                role(e) == "AXGroup"
                    && !find(e) { x, k in k == "AXComboBox" && string(x, "AXDescription") == "Message input" }
                        .isEmpty
            }, .target)
        func heading(_ e: Element) -> String {
            guard role(e) == "AXHeading" else { return "" }
            return children(e).filter { role($0) == "AXStaticText" }.map { string($0, "AXValue") }.joined()
        }
        let log = try one(
            find(pane) { e, k in
                k == "AXGroup" && children(e).prefix(3).contains { heading($0) == "Conversation Log" }
            }, .target)
        let rows = children(log)
        return try receipt(headings: rows.map(heading)) { index in
            if notice.isEmpty { return false }
            let parts = find(rows[index]) { _, kind in kind == "AXStaticText" }
            return parts.count == 1 && string(parts[0], "AXValue") == notice
        }
    }

    func send(_ target: Address, _ notice: String) throws -> String {
        guard !notice.isEmpty, try state(target, notice) == "absent" else { throw Block.busy }
        let input = try composer(target)
        _ = AXUIElementSetAttributeValue(input, "AXFocused" as CFString, kCFBooleanTrue)
        usleep(80000)
        guard try CFEqual(input, composer(target)),
            AXUIElementSetAttributeValue(input, "AXValue" as CFString, notice as CFString) == .success
        else { throw Block.draft }
        usleep(260000)
        let button = try one(
            find(page()) { e, k in k == "AXButton" && string(e, "AXDescription") == "Send message" }, .uncertain)
        guard attribute(button, "AXEnabled") as? Bool == true,
            try CFEqual(input, composer(target, text: notice))
        else { throw Block.uncertain }
        try press(button, .uncertain)
        for _ in 0..<24 {
            usleep(150000)
            let status = try state(target, notice)
            if ["running", "completed"].contains(status) {
                _ = try composer(target)
                return status
            }
        }
        throw Block.uncertain
    }

    func run(target: Address, mode: String, notice: String, expected: String) throws {
        let original = try Address(page())
        if original.thread == target.thread && original != target { throw Block.identity }
        if original != target {
            guard front != pid else { throw Block.focus }
            _ = try link(original)
            try select(target, from: original)
        }
        defer {
            if original != target, (try? composer(target)) != nil {
                try? select(original, from: target)
            }
        }
        let token = try account(target)
        guard expected.isEmpty || token == expected else { throw Block.identity }
        let status: String
        switch mode {
        case "caller":
            // A metadata lookup can address another conversation. Require
            // independent evidence of an active native tool turn as well.
            guard try state(target, "") == "busy" else { throw Block.identity }
            status = "verified"
        case "verify": status = "verified"
        case "send": status = try send(target, notice)
        case "inspect": status = try state(target, notice)
        default: throw Block.target
        }
        print(token, status)
    }
}

#if !RECEIPT_TEST
    do {
        let env = ProcessInfo.processInfo.environment
        guard let pid = pid_t(env["TH_PID"] ?? "") else { throw Block.identity }
        try Desktop(pid).run(
            target: Address(thread: env["TH_THREAD"] ?? "", project: env["TH_PROJECT"] ?? ""),
            mode: env["TH_MODE"] ?? "", notice: env["TH_NOTICE"] ?? "", expected: env["TH_ACCOUNT"] ?? "")
    } catch let reason as Block {
        print(reason.rawValue)
        exit(1)
    } catch { exit(1) }
#endif
