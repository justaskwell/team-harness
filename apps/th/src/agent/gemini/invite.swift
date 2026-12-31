// An attended setup can select its own profile and executable. Only compare
// the final command reference. Never interpret, return or run the prefix.
func attendedInput(_ text: String, _ command: String) -> Bool {
    guard !command.isEmpty, !text.contains(where: { $0.isNewline }),
        text.components(separatedBy: command).count == 2
    else { return false }
    let flag = " --json"
    let input = text.hasSuffix(flag) ? text.dropLast(flag.count) : text[...]
    guard input.hasSuffix(command) else { return false }
    guard let separator = input.dropLast(command.count).last else { return true }
    return separator == "/" || separator == " " || separator == "\t"
}

// A project-scoped new page has no native conversation ID until Send.
// A generic New Conversation button or a project title cannot select it.
func freshRoot(_ opened: Address, anchor: Address, original: Address) throws {
    guard !opened.thread.isEmpty, opened.project == anchor.project,
        opened.thread != anchor.thread, opened.thread != original.thread
    else { throw Block.uncertain }
}

extension Desktop {
    private func projectLink(_ root: Address, from anchor: Address) throws -> Element {
        let p = try page()
        guard try Address(p) == anchor, let origin = route(p),
            let sidebar = children(p).first else { throw Block.target }
        return try one(find(sidebar) { element, kind in
            guard kind == "AXLink", let url = route(element),
                url.scheme == origin.scheme, url.port == origin.port
            else { return false }
            return (try? Address(url: url, allowRoot: true)) == root
        }, .projectLink)
    }

    private func emptyProject(_ root: Address) throws {
        let p = try page()
        guard try Address(p, allowRoot: true) == root else { throw Block.focus }
        let controls = buttons(p)
        if needsApproval(controls) { throw Block.approval }
        if controls.contains(where: { $0.hasPrefix("Stop ") }) { throw Block.busy }
        // The old conversation may still be mounted during navigation.
        guard find(p, where: { e, kind in
            if ["AXDialog", "AXSheet", "AXMenu"].contains(kind) { return true }
            guard kind == "AXHeading" else { return false }
            return children(e).contains { role($0) == "AXStaticText"
                && ["Conversation Log", "You said", "Agent working", "Agent said"].contains(string($0, "AXValue")) }
        }).isEmpty else { throw Block.window }
    }

    func invite(_ anchor: Address, _ notice: String, _ token: String, _ original: Address) throws -> String {
        try requireIdle(state(anchor, ""))
        _ = try link(anchor)
        let root = Address(thread: "", project: anchor.project)
        let project = try projectLink(root, from: anchor)
        let input = try composer(anchor)
        let current: Element
        do { current = try projectLink(root, from: anchor) }
        catch Block.projectLink { throw Block.focus } // A change is not a missing capability.
        guard CFEqual(project, current), try CFEqual(input, composer(anchor)) else { throw Block.focus }
        try window.press(project, .target, worker: true)
        var back: Address? = root
        defer {
            // A draft, changed view, lost focus or uncertain submission
            // belongs to the user. Never chase a new selection.
            if let back, (try? composer(back)) != nil,
                !back.thread.isEmpty || (try? emptyProject(back)) != nil {
                try? select(anchor, from: back)
            }
        }
        try waitFor(24, delay: 100000, failure: .target) { () -> Void? in
            let now = try Address(page(), allowRoot: true)
            if now == anchor { return nil }
            guard now == root else { throw Block.focus }
            _ = try composer(root)
            return ()
        }
        try emptyProject(root)
        guard try account(root) == token else { throw Block.identity }
        do {
            try window.submit(notice, composer: { try composer(root, text: $0) }, sendButton: {
                try one(find(page()) { e, k in
                    k == "AXButton" && string(e, "AXDescription") == "Send message"
                }, .busy)
            }, idle: { try emptyProject(root) })
        } catch Block.uncertain {
            back = nil
            throw Block.uncertain
        }
        back = nil
        let opened: Address = try waitFor(24, delay: 150000, failure: .uncertain) {
            let now = try Address(page(), allowRoot: true)
            if now == root { return nil }
            try freshRoot(now, anchor: anchor, original: original)
            let result: String
            do { result = try state(now, notice, rule: .invitation) }
            catch Block.target { return nil } // The transcript can load after the URL.
            switch result {
            case "running", "completed": break
            case "approval": throw Block.approval
            case "stopped": throw Block.stopped
            default: return nil
            }
            _ = try composer(now)
            return now
        }
        back = opened
        return opened.thread
    }
}
