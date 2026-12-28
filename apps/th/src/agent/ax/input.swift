// Tree walks can cross a user's navigation or keystroke. Recheck the live
// address, focus and exact text at the end of every composer lookup.
func checkInput<Address: Equatable>(_ target: Address, current: Address, expected: String,
    value: String?, front: pid_t?, active: pid_t?) throws {
    try checkFocus(front, active)
    guard current == target else { throw Block.target }
    guard value == expected else { throw Block.draft }
}

// Permission comes from the parent after its durable submission record.
// No cleanup after the click might have landed, even if AX reports an error.
func submitDraft<Button>(prepare: () throws -> Button, permit: () -> String?,
    validate: (Button) throws -> Void, discard: () throws -> Void,
    press: (Button) throws -> Void) throws {
    let button: Button
    do {
        button = try prepare()
        guard permit() == "press" else { throw Block.uncertain }
        try validate(button)
    } catch {
        try? discard()
        throw error
    }
    try press(button)
}

extension TrustedWindow {
    func submit(_ notice: String, composer: (String) throws -> Element,
                sendButton: () throws -> Element, idle: () throws -> Void) throws {
        guard !notice.isEmpty else { throw Block.draft }
        try idle()
        let input = try composer("")
        try checked(worker: true)
        _ = AXUIElementSetAttributeValue(input, "AXFocused" as CFString, kCFBooleanTrue)
        usleep(80000)
        try checked(worker: true)
        guard try CFEqual(input, composer("")) else { throw Block.draft }

        func button() throws -> Element {
            let control = try sendButton()
            guard attribute(control, "AXEnabled") as? Bool == true,
                try CFEqual(input, composer(notice))
            else { throw Block.draft }
            return control
        }
        try submitDraft(prepare: {
            guard AXUIElementSetAttributeValue(input, "AXValue" as CFString, notice as CFString) == .success
            else { throw Block.draft }
            usleep(260000)
            let control = try button()
            try idle()
            return control
        }, permit: {
            FileHandle.standardOutput.write(Data("ready\n".utf8))
            return readLine()
        }, validate: { control in
            try idle()
            guard try CFEqual(control, button()) else { throw Block.focus }
        }, discard: {
            try checked(worker: true)
            guard try CFEqual(input, composer(notice)) else { throw Block.draft }
            _ = AXUIElementSetAttributeValue(input, "AXValue" as CFString, "" as CFString)
        }, press: { control in
            try press(control, .uncertain, worker: true)
        })
    }
}
