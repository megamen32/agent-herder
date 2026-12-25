import XCTest

final class ProbeTests: XCTestCase {
  let safari = XCUIApplication(bundleIdentifier: "com.apple.mobilesafari")
  let springboard = XCUIApplication(bundleIdentifier: "com.apple.springboard")
  let users = ["d-llm", "d-grafana", "u-llm", "u-grafana", "r-llm", "p-parent", "p-llm", "c-sauce"]

  func shot(_ name: String) {
    let a = XCTAttachment(screenshot: XCUIScreen.main.screenshot()); a.name = name; a.lifetime = .keepAlways; add(a)
  }
  func register(_ set: String) -> String {
    let app = XCUIApplication(); app.launchEnvironment["SET"] = set; app.launch()
    let status = app.staticTexts["status"]
    _ = status.waitForExistence(timeout: 20); sleep(2)
    if status.label == "disabled" {
      app.buttons["enable"].tap(); sleep(3); shot("enable-prompt")
      for host in [springboard, app] {
        for title in ["Turn On", "Turn On AutoFill", "Allow", "OK", "Continue"] where host.buttons[title].exists { host.buttons[title].tap(); sleep(3); break }
      }
      print("PROBE-UI \(springboard.debugDescription.prefix(3000))")
    }
    sleep(2); shot("status-\(set)")
    return status.label
  }
  func visit(_ host: String, _ set: String, picker: Bool = false) {
    safari.activate()
    safari.open(URL(string: "https://\(host)/")!)
    sleep(5)
    let field = safari.webViews.textFields.firstMatch
    guard field.waitForExistence(timeout: 30) else { print("PROBE \(set) \(host) NO-FIELD"); shot("nofield-\(set)-\(host)"); print(safari.debugDescription.prefix(5000)); return }
    field.tap(); sleep(4); if safari.keyboards.count == 0 { field.tap(); sleep(4) }
    let tree = safari.debugDescription
    let title = safari.webViews.staticTexts.firstMatch.label
    print("PROBE \(set) \(host) page=\(title) keyboard=\(safari.keyboards.count) SUGGESTED=\(users.filter { tree.contains($0) })")
    shot("\(set)-\(host)")
    if picker {
      for l in tree.split(separator: "\n") where l.contains("asswords") || l.contains("AutoFill") || l.contains("Button") { print("PROBE-TREE \(l)") }
      let b = safari.buttons.matching(NSPredicate(format: "label CONTAINS[c] 'password'")).firstMatch
      if b.exists { b.tap(); sleep(4); shot("picker-\(set)-\(host)")
        for a in [safari, springboard] { for l in a.debugDescription.split(separator: "\n") where l.contains("RECEIVED") || l.contains("ProbeFill") { print("PROBE-PICKER \(host) \(l)") } } }
    }
  }
  func run(_ set: String, _ hosts: [String]) {
    let s = register(set); print("PROBE-STATUS \(set) \(s)")
    XCTAssertTrue(s.hasPrefix("registered"), s)
    for h in hosts { visit(h + ".localtest.me", set) }
  }
  let all = ["llm", "admin.llm", "grafana", "other"]
  func test0Control() { print("PROBE-STATUS \(register("control"))"); visit("www.saucedemo.com", "control", picker: true) }
  func test1Domain() { run("domain", all) }
  func test2Url() { run("url", all) }
  func test3Regex() { run("regex", all) }
  func test4Parent() { run("parent", ["llm", "other"]) }
  func test5Picker() { _ = register("domain"); visit("admin.llm.localtest.me", "domain", picker: true) }
}
