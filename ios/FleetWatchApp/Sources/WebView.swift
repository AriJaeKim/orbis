import Foundation
import SwiftUI
import UIKit
import WebKit

enum FleetWatchTheme {
    private static let rgbChannelMax: Double = 255.0
    private static let canvasRed: Double = 0x13
    private static let canvasGreen: Double = 0x13
    private static let canvasBlue: Double = 0x14

    static let canvasHex = "#131314"

    static var canvasColor: Color {
        Color(
            red: canvasRed / rgbChannelMax,
            green: canvasGreen / rgbChannelMax,
            blue: canvasBlue / rgbChannelMax
        )
    }

    static var canvasUIColor: UIColor {
        UIColor(
            red: CGFloat(canvasRed / rgbChannelMax),
            green: CGFloat(canvasGreen / rgbChannelMax),
            blue: CGFloat(canvasBlue / rgbChannelMax),
            alpha: 1.0
        )
    }
}

enum ServerURLValidator {
    static let maxLength = 256
    private static let minPort = 1
    private static let maxPort = 65_535
    private static let defaultHttpsPort = 443
    private static let defaultHttpPort = 80
    private static let tailscaleHostSuffix = ".ts.net"
    private static let loopbackHosts: Set<String> = ["localhost", "127.0.0.1", "::1"]
    private static let minPrintableASCII: UInt32 = 0x21
    private static let asciiDelete: UInt32 = 0x7F

    static func normalizedURL(from raw: String) -> URL? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.count <= maxLength else {
            return nil
        }
        guard trimmed.unicodeScalars.allSatisfy({ $0.value >= minPrintableASCII && $0.value != asciiDelete }) else {
            return nil
        }
        guard let components = URLComponents(string: trimmed),
              let scheme = components.scheme?.lowercased(),
              let host = components.host?.lowercased(),
              !host.isEmpty else {
            return nil
        }
        guard components.user == nil, components.password == nil else {
            return nil
        }
        guard components.query == nil, components.fragment == nil else {
            return nil
        }
        if let port = components.port, !(minPort...maxPort).contains(port) {
            return nil
        }
        let isAllowedScheme = scheme == "https" || (scheme == "http" && loopbackHosts.contains(host))
        guard isAllowedScheme else {
            return nil
        }
        return components.url
    }

    static func isSameOrigin(_ expected: URL, _ candidate: URL) -> Bool {
        guard let expectedScheme = expected.scheme?.lowercased(),
              let candidateScheme = candidate.scheme?.lowercased(),
              let expectedHost = expected.host?.lowercased(),
              let candidateHost = candidate.host?.lowercased() else {
            return false
        }
        return expectedScheme == candidateScheme
            && expectedHost == candidateHost
            && effectivePort(for: expected) == effectivePort(for: candidate)
    }

    static func isTailscaleHost(_ url: URL?) -> Bool {
        guard let host = url?.host?.lowercased() else {
            return false
        }
        return host.hasSuffix(tailscaleHostSuffix)
    }

    private static func effectivePort(for url: URL) -> Int {
        if let port = url.port {
            return port
        }
        return url.scheme?.lowercased() == "https" ? defaultHttpsPort : defaultHttpPort
    }
}

struct WebLoadFailure: Equatable {
    let message: String
    let isTLSError: Bool
    let isTailscaleHost: Bool
}

@MainActor
final class WebViewController: ObservableObject {
    /// Script message channel the web UI posts `{settingsOpen: Bool}` to.
    static let chromeMessageName = "fwChrome"
    private static let settingsOpenKey = "settingsOpen"

    @Published var isLoading = false
    @Published var loadFailure: WebLoadFailure?
    /// True while the web Settings sheet is open, so the native gear can step aside.
    @Published private(set) var webSettingsOpen = false

    fileprivate weak var webView: WKWebView?
    fileprivate var trustedOriginURL: URL?
    private var currentNavigationID: Int = 0
    private var failedNavigationID: Int = -1

    func load(url: URL) {
        trustedOriginURL = url
        loadFailure = nil
        let request = URLRequest(url: url, cachePolicy: .useProtocolCachePolicy)
        webView?.load(request)
    }

    func reload(fallbackURL: URL?) {
        loadFailure = nil
        if let webView,
           let currentURL = webView.url,
           let trusted = trustedOriginURL,
           ServerURLValidator.isSameOrigin(trusted, currentURL) {
            webView.reload()
        } else if let fallbackURL {
            load(url: fallbackURL)
        }
    }

    fileprivate func attach(_ webView: WKWebView, initialURL: URL?) {
        self.webView = webView
        if let initialURL {
            load(url: initialURL)
        }
    }

    fileprivate func applyChromeMessage(_ body: Any) {
        guard let fields = body as? [String: Any],
              let open = fields[Self.settingsOpenKey] as? Bool else {
            return
        }
        webSettingsOpen = open
    }

    fileprivate func markNavigationStarted() -> Int {
        currentNavigationID += 1
        isLoading = true
        // A new page starts with its Settings sheet closed.
        webSettingsOpen = false
        return currentNavigationID
    }

    fileprivate func markNavigationFinished(id: Int) {
        guard id == currentNavigationID, id > failedNavigationID else {
            return
        }
        isLoading = false
        failedNavigationID = -1
        loadFailure = nil
    }

    fileprivate func markNavigationFailed(id: Int, error: NSError) {
        guard id == currentNavigationID else { return }
        isLoading = false
        if error.domain == NSURLErrorDomain && error.code == NSURLErrorCancelled {
            return
        }
        failedNavigationID = id
        let tlsErrorCodes: Set<Int> = [
            NSURLErrorSecureConnectionFailed,
            NSURLErrorServerCertificateHasBadDate,
            NSURLErrorServerCertificateUntrusted,
            NSURLErrorServerCertificateHasUnknownRoot,
            NSURLErrorServerCertificateNotYetValid,
            NSURLErrorClientCertificateRejected,
            NSURLErrorClientCertificateRequired
        ]
        let isTLS = error.domain == NSURLErrorDomain && tlsErrorCodes.contains(error.code)
        loadFailure = WebLoadFailure(
            message: error.localizedDescription,
            isTLSError: isTLS,
            isTailscaleHost: ServerURLValidator.isTailscaleHost(trustedOriginURL)
        )
    }

    fileprivate func markContentProcessTerminationExhausted() {
        isLoading = false
        webSettingsOpen = false
        loadFailure = WebLoadFailure(
            message: "Web content process terminated repeatedly. Tap Reload to try again.",
            isTLSError: false,
            isTailscaleHost: ServerURLValidator.isTailscaleHost(trustedOriginURL)
        )
    }
}

/// WKUserContentController retains its handlers strongly; this proxy holds the coordinator
/// weakly so the web view and coordinator do not keep each other alive.
@MainActor
private final class WeakScriptMessageHandler: NSObject, WKScriptMessageHandler {
    private weak var target: WKScriptMessageHandler?

    init(target: WKScriptMessageHandler) {
        self.target = target
    }

    func userContentController(
        _ userContentController: WKUserContentController,
        didReceive message: WKScriptMessage
    ) {
        target?.userContentController(userContentController, didReceive: message)
    }
}

struct WebView: UIViewRepresentable {
    @ObservedObject var controller: WebViewController
    let initialURL: URL?

    func makeCoordinator() -> Coordinator {
        Coordinator(controller: controller)
    }

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.allowsInlineMediaPlayback = true
        configuration.defaultWebpagePreferences.allowsContentJavaScript = true
        configuration.userContentController.add(
            WeakScriptMessageHandler(target: context.coordinator),
            name: WebViewController.chromeMessageName
        )

        let webView = WKWebView(frame: .zero, configuration: configuration)
        webView.navigationDelegate = context.coordinator
        webView.uiDelegate = context.coordinator
        webView.allowsBackForwardNavigationGestures = true
        webView.isOpaque = false
        webView.backgroundColor = FleetWatchTheme.canvasUIColor
        webView.scrollView.backgroundColor = FleetWatchTheme.canvasUIColor
        webView.scrollView.contentInsetAdjustmentBehavior = .automatic

        controller.attach(webView, initialURL: initialURL)
        return webView
    }

    func updateUIView(_ uiView: WKWebView, context: Context) {
        uiView.backgroundColor = FleetWatchTheme.canvasUIColor
        uiView.scrollView.backgroundColor = FleetWatchTheme.canvasUIColor
    }

    static func dismantleUIView(_ uiView: WKWebView, coordinator: Coordinator) {
        uiView.uiDelegate = nil
        uiView.navigationDelegate = nil
        coordinator.cancelDialog()
        uiView.configuration.userContentController.removeScriptMessageHandler(
            forName: WebViewController.chromeMessageName
        )
    }

    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler {
        /// Rolling window matching Android's WebViewRecovery.RetryWindow (max 2 automatic retries per 30s).
        private struct RetryWindow {
            private static let windowSeconds: TimeInterval = 30
            private var older: TimeInterval = -windowSeconds
            private var newer: TimeInterval = -windowSeconds

            mutating func allow(now: TimeInterval) -> Bool {
                guard now - older >= Self.windowSeconds else { return false }
                older = newer
                newer = now
                return true
            }
        }

        private let controller: WebViewController
        private var activeNavigation: (navigation: WKNavigation, id: Int)?
        private var dialog: UIAlertController?
        private var reply: ((String?) -> Void)?
        private var retryWindow = RetryWindow()

        private func takeNavigation(_ navigation: WKNavigation?) -> Int? {
            guard let active = activeNavigation, active.navigation === navigation else { return nil }
            activeNavigation = nil
            return active.id
        }

        fileprivate func cancelDialog() {
            dialog?.dismiss(animated: false)
            finishDialog(nil)
        }

        private func finishDialog(_ result: String?) {
            let completion = reply
            reply = nil
            dialog = nil
            completion?(result)
        }

        private func presentDialog(_ webView: WKWebView, frame: WKFrameInfo, message: String,
                                   cancellable: Bool, input: Bool = false, defaultText: String? = nil,
                                   completion: @escaping (String?) -> Void) {
            guard dialog == nil, frame.isMainFrame,
                  let trusted = controller.trustedOriginURL, let origin = frame.request.url,
                  ServerURLValidator.isSameOrigin(trusted, origin),
                  let presenter = webView.window?.rootViewController,
                  presenter.viewIfLoaded?.window != nil, presenter.presentedViewController == nil,
                  !presenter.isBeingDismissed else {
                completion(nil)
                return
            }
            let alert = UIAlertController(title: origin.host, message: message, preferredStyle: .alert)
            if input { alert.addTextField { $0.text = defaultText } }
            if cancellable {
                alert.addAction(UIAlertAction(title: "Cancel", style: .cancel) { [weak self, weak alert] _ in
                    guard let alert, self?.dialog === alert else { return }
                    self?.finishDialog(nil)
                })
            }
            alert.addAction(UIAlertAction(title: "OK", style: .default) { [weak self, weak alert] _ in
                guard let alert, self?.dialog === alert else { return }
                self?.finishDialog(alert.textFields?.first?.text ?? "")
            })
            dialog = alert
            reply = completion
            presenter.present(alert, animated: true)
            if alert.presentingViewController == nil { cancelDialog() }
        }

        func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
                     initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
            presentDialog(webView, frame: frame, message: message, cancellable: false) { _ in
                completionHandler()
            }
        }

        func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                     initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
            presentDialog(webView, frame: frame, message: message, cancellable: true) {
                completionHandler($0 != nil)
            }
        }

        func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String,
                     defaultText: String?, initiatedByFrame frame: WKFrameInfo,
                     completionHandler: @escaping (String?) -> Void) {
            presentDialog(webView, frame: frame, message: prompt, cancellable: true,
                          input: true, defaultText: defaultText, completion: completionHandler)
        }

        init(controller: WebViewController) {
            self.controller = controller
        }

        func userContentController(
            _ userContentController: WKUserContentController,
            didReceive message: WKScriptMessage
        ) {
            guard message.name == WebViewController.chromeMessageName,
                  message.frameInfo.isMainFrame,
                  let trusted = controller.trustedOriginURL,
                  let origin = message.frameInfo.request.url,
                  ServerURLValidator.isSameOrigin(trusted, origin) else {
                return
            }
            controller.applyChromeMessage(message.body)
        }

        func webView(
            _ webView: WKWebView,
            decidePolicyFor navigationAction: WKNavigationAction,
            decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
        ) {
            guard let targetURL = navigationAction.request.url else {
                decisionHandler(.cancel)
                return
            }
            if navigationAction.targetFrame?.isMainFrame == false {
                decisionHandler(.allow)
                return
            }
            if let trusted = controller.trustedOriginURL,
               ServerURLValidator.isSameOrigin(trusted, targetURL) {
                decisionHandler(.allow)
                return
            }
            if navigationAction.navigationType == .linkActivated,
               let scheme = targetURL.scheme?.lowercased(),
               scheme == "https" || scheme == "http" {
                UIApplication.shared.open(targetURL)
            }
            decisionHandler(.cancel)
        }

        func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
            guard let navigation else { return }
            activeNavigation = (navigation, controller.markNavigationStarted())
            cancelDialog()
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            guard let id = takeNavigation(navigation) else { return }
            controller.markNavigationFinished(id: id)
        }

        func webView(
            _ webView: WKWebView,
            didFailProvisionalNavigation navigation: WKNavigation!,
            withError error: Error
        ) {
            guard let id = takeNavigation(navigation) else { return }
            controller.markNavigationFailed(id: id, error: error as NSError)
        }

        func webView(
            _ webView: WKWebView,
            didFail navigation: WKNavigation!,
            withError error: Error
        ) {
            guard let id = takeNavigation(navigation) else { return }
            controller.markNavigationFailed(id: id, error: error as NSError)
        }

        func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
            guard controller.webView === webView else { return }
            activeNavigation = nil
            cancelDialog()
            if retryWindow.allow(now: ProcessInfo.processInfo.systemUptime) {
                controller.reload(fallbackURL: controller.trustedOriginURL)
            } else {
                controller.markContentProcessTerminationExhausted()
            }
        }

        func webView(
            _ webView: WKWebView,
            createWebViewWith configuration: WKWebViewConfiguration,
            for navigationAction: WKNavigationAction,
            windowFeatures: WKWindowFeatures
        ) -> WKWebView? {
            if navigationAction.targetFrame == nil, let url = navigationAction.request.url {
                if let trusted = controller.trustedOriginURL,
                   ServerURLValidator.isSameOrigin(trusted, url) {
                    webView.load(navigationAction.request)
                } else if let scheme = url.scheme?.lowercased(),
                          scheme == "https" || scheme == "http" {
                    UIApplication.shared.open(url)
                }
            }
            return nil
        }
    }
}
