import UIKit
import AuthenticationServices

class ProviderVC: ASCredentialProviderViewController {
  override func prepareCredentialList(for serviceIdentifiers: [ASCredentialServiceIdentifier]) {
    let label = UILabel()
    label.numberOfLines = 0
    label.accessibilityIdentifier = "received"
    label.text = "RECEIVED " + serviceIdentifiers.map { "\($0.type == .domain ? "domain" : "url"):\($0.identifier)" }.joined(separator: " | ")
    label.frame = view.bounds.insetBy(dx: 20, dy: 80)
    view.backgroundColor = .systemBackground
    view.addSubview(label)
  }
  override func provideCredentialWithoutUserInteraction(for r: any ASCredentialRequest) {
    extensionContext.completeRequest(withSelectedCredential: ASPasswordCredential(user: r.credentialIdentity.user, password: "pw"))
  }
}
