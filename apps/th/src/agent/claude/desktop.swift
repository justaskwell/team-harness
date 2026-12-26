import Foundation

func canonicalThread(_ value: String) -> Bool {
    value.utf8.count == 36 && value != "00000000-0000-0000-0000-000000000000"
        && UUID(uuidString: value)?.uuidString.lowercased() == value
}

// Compare the original spelling, without decoding or dropping URL components.
func matches(_ url: URL, _ expected: String) -> Bool {
    canonicalThread(expected) && url.baseURL == nil
        && url.absoluteString == "https://claude.ai/chat/" + expected
}

// A native, inactive single button can be exposed as a separate window.
// Only a standard document can supply the page. Never ignore another page,
// an active prompt or a window whose contents cannot be classified.
enum Surface {
    case document, accessory, ambiguous
}

func classify(_ kind: String, main: Bool?, focused: Bool?, modal: Bool?, children: [String]) -> Surface {
    if kind == "AXStandardWindow" && main == true && modal == false { return .document }
    if kind == "AXDialog" && main == false && focused == false && modal == false
        && children == ["AXButton"] { return .accessory }
    return .ambiguous
}

func documentIndex(_ surfaces: [Surface]) -> Int? {
    guard !surfaces.contains(.ambiguous), surfaces.filter({ $0 == .document }).count == 1
    else { return nil }
    return surfaces.firstIndex(of: .document)
}

// MARK: - Live probe

import AppKit
import ApplicationServices
import Security

// A matching address is only an observation. It proves no caller or account.
enum Observation: String, Error {
    case matched, other, unavailable, unsupported, signature, permission, window, locked, changed
}

func checkSession(_ parent: pid_t) throws {
    guard parent > 1, getppid() == parent else { throw Observation.changed }
    guard let session = CGSessionCopyCurrentDictionary() as? [String: Any],
        session[kCGSessionOnConsoleKey as String] as? Bool == true,
        session[kCGSessionLoginDoneKey as String] as? Bool == true
    else { throw Observation.locked }
    if let locked = session["CGSSessionScreenIsLocked"], locked as? Bool != false {
        throw Observation.locked
    }
    guard AXIsProcessTrusted() else { throw Observation.permission }
}

func verifiedProcess() throws -> pid_t {
    let bundle = "com.anthropic.claudefordesktop"
    let apps = NSRunningApplication.runningApplications(withBundleIdentifier: bundle)
    guard apps.count == 1, !apps[0].isTerminated else { throw Observation.unavailable }
    let pid = apps[0].processIdentifier
    let flags = SecCSFlags(rawValue: 0)
    let policy =
        "anchor apple generic and identifier \"\(bundle)\" and certificate leaf[subject.OU] = \"Q6L2SF6YDW\""
    var code: SecCode?
    var requirement: SecRequirement?
    var snapshot: SecStaticCode?
    var info: CFDictionary?
    guard pid > 1,
        SecCodeCopyGuestWithAttributes(nil, [kSecGuestAttributePid: pid] as CFDictionary, flags, &code)
            == errSecSuccess, let code,
        SecRequirementCreateWithString(policy as CFString, flags, &requirement) == errSecSuccess,
        let requirement, SecCodeCheckValidity(code, flags, requirement) == errSecSuccess,
        SecCodeCopyStaticCode(code, flags, &snapshot) == errSecSuccess, let snapshot,
        SecCodeCopySigningInformation(snapshot, flags, &info) == errSecSuccess, let info
    else { throw Observation.signature }
    guard let plist = (info as NSDictionary)[kSecCodeInfoPList] as? [String: Any],
        plist["CFBundleShortVersionString"] as? String == "20.3155.1"
    else { throw Observation.unsupported }
    return pid
}

typealias Element = AXUIElement

func attribute(_ element: Element, _ key: String) throws -> CFTypeRef? {
    var value: CFTypeRef?
    switch AXUIElementCopyAttributeValue(element, key as CFString, &value) {
    case .success: return value
    case .attributeUnsupported, .noValue: return nil
    case .apiDisabled: throw Observation.permission
    default: throw Observation.unavailable
    }
}

struct Target {
    let window: Element
    let page: Element

    init(_ app: Element) throws {
        guard let windows = try attribute(app, "AXWindows") as? [Element], windows.count <= 8
        else { throw Observation.window }
        let surfaces = try windows.map { element -> Surface in
            guard let kind = try attribute(element, "AXSubrole") as? String,
                let children = try attribute(element, "AXChildren") as? [Element],
                children.count <= 256 else { return .ambiguous }
            return try classify(kind, main: attribute(element, "AXMain") as? Bool,
                focused: attribute(element, "AXFocused") as? Bool,
                modal: attribute(element, "AXModal") as? Bool,
                children: children.map { try attribute($0, "AXRole") as? String ?? "" })
        }
        guard let index = documentIndex(surfaces) else { throw Observation.window }
        window = windows[index]
        // Walk only the native chrome. Never descend into any web document.
        var stack = [window]
        var root: Element?
        var remaining = 256
        while let item = stack.popLast() {
            guard remaining > 0, let role = try attribute(item, "AXRole") as? String
            else { throw Observation.window }
            remaining -= 1
            if role == "AXWebArea" {
                guard root == nil else { throw Observation.window }
                root = item
            } else if role == "AXSheet" || role == "AXDialog" {
                throw Observation.window
            } else if let raw = try attribute(item, "AXChildren") {
                guard let children = raw as? [Element], children.count + stack.count <= remaining
                else { throw Observation.window }
                stack.append(contentsOf: children)
            }
        }
        guard let root else { throw Observation.window }
        page = root
    }

    func shows(_ expected: String) throws -> Bool {
        guard let url = try attribute(page, "AXURL") as? URL else { throw Observation.unavailable }
        return matches(url, expected)
    }
}

func probe() throws -> Observation {
    guard let raw = getenv("TH_CLAUDE_THREAD"), let thread = String(validatingCString: raw),
        canonicalThread(thread), let parentValue = getenv("TH_PARENT_PID"),
        let value = String(validatingCString: parentValue), let parent = pid_t(value),
        String(parent) == value, parent > 1
    else { return .unavailable }
    try checkSession(parent)
    let pid = try verifiedProcess()
    let app = AXUIElementCreateApplication(pid)
    guard AXUIElementSetMessagingTimeout(app, 1.5) == .success else { return .unavailable }
    let first = try Target(app)
    guard try first.shows(thread) else { return .other }

    try checkSession(parent)
    guard try verifiedProcess() == pid else { return .changed }
    let last = try Target(app)
    guard CFEqual(first.window, last.window), CFEqual(first.page, last.page),
        try last.shows(thread) else { return .changed }
    try checkSession(parent)
    return .matched
}

do {
    print(try probe().rawValue)
} catch let observation as Observation {
    print(observation.rawValue)
} catch {
    print(Observation.unavailable.rawValue)
}
