import SwiftUI
import AuthenticationServices

typealias Reg = (user: String, id: String, type: ASCredentialServiceIdentifier.IdentifierType)
let sets: [String: [Reg]] = [
  "control": [("c-sauce", "www.saucedemo.com", .domain)],
  // What Bitwarden 2026.12.0 does for Host / base-domain logins.
  "domain": [("d-llm", "llm.localtest.me", .domain), ("d-grafana", "grafana.localtest.me", .domain)],
  // What older versions did, and what is still done for Exact / Starts with / Regex.
  "url": [("u-llm", "https://llm.localtest.me", .URL), ("u-grafana", "https://grafana.localtest.me", .URL)],
  "regex": [("r-llm", "^https?://([a-z0-9-]+\\.)*llm\\.localtest\\.me", .URL)],
  "parent": [("p-parent", "localtest.me", .domain), ("p-llm", "llm.localtest.me", .domain)],
]

@main struct ProbeApp: App {
  @State var status = "starting"
  var body: some Scene {
    WindowGroup {
      VStack(spacing: 20) {
        Text(status).accessibilityIdentifier("status")
        Button("enable") { Task {
          let ok = await ASSettingsHelper.requestToTurnOnCredentialProviderExtension()
          status = "enabled=\(ok)"; await register() } }
      }.task { await register() }
    }
  }
  func register() async {
    let store = ASCredentialIdentityStore.shared
    let state = await store.state()
    guard state.isEnabled else { status = "disabled"; return }
    let name = ProcessInfo.processInfo.environment["SET"] ?? "domain"
    let ids = sets[name]!.map { ASPasswordCredentialIdentity(serviceIdentifier: .init(identifier: $0.id, type: $0.type), user: $0.user, recordIdentifier: $0.user) }
    do { try await store.replaceCredentialIdentities(ids); status = "registered \(name) \(ids.count)" } catch { status = "error \(error)" }
  }
}
