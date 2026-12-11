import Foundation
import SwiftUI

private enum ContentLayout {
    static let settingsIconSize: CGFloat = 16
    static let settingsIconOpacity: Double = 0.9
    static let settingsButtonSize: CGFloat = 36
    static let settingsButtonPadding: CGFloat = 10
    static let settingsButtonOpacity: Double = 0.72
    static let settingsBorderOpacity: Double = 0.14
    static let settingsBorderWidth: CGFloat = 1
    static let overlaySpacing: CGFloat = 16
    static let overlayHorizontalPadding: CGFloat = 28
    static let overlayBackdropOpacity: Double = 0.96
    static let buttonRowSpacing: CGFloat = 12
}

private enum UpdateCheckPolicy {
    static let timeoutSeconds: TimeInterval = 10
    static let maxResponseBytes = 65_536
    static let maxRedirects = 2
    static let manifestPath = "/download/fleet-watch.json"
    static let healthPath = "/healthz"
    static let httpOK = 200
    static let httpNotFound = 404
    static let responseTooLargeErrorCode = -1
}

private struct ServerVersionPayload: Decodable {
    let version: String?
}

private final class SameOriginRedirectDelegate: NSObject, URLSessionTaskDelegate {
    private let trustedOrigin: URL
    private var redirectCount = 0

    init(trustedOrigin: URL) {
        self.trustedOrigin = trustedOrigin
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        guard redirectCount < UpdateCheckPolicy.maxRedirects,
              let nextURL = request.url,
              ServerURLValidator.isSameOrigin(trustedOrigin, nextURL) else {
            completionHandler(nil)
            return
        }
        redirectCount += 1
        completionHandler(request)
    }
}

struct ContentView: View {
    private static let serverURLStorageKey = "fw_server_url"
    private static let placeholderServerURL = "https://fleet-watch.example:8444"

    @AppStorage(Self.serverURLStorageKey) private var savedServerURL = ""
    @StateObject private var webController = WebViewController()
    @State private var showingSettings = false

    private var activeURL: URL? {
        ServerURLValidator.normalizedURL(from: savedServerURL)
    }

    var body: some View {
        ZStack(alignment: .topTrailing) {
            FleetWatchTheme.canvasColor
                .ignoresSafeArea()

            if let url = activeURL {
                WebView(controller: webController, initialURL: url)
                    .background(FleetWatchTheme.canvasColor)
            } else {
                unconfiguredOverlay
            }

            if let failure = webController.loadFailure, activeURL != nil {
                offlineOverlay(failure: failure)
            }

            // The web Settings sheet has its own Close button in this corner.
            if !webController.webSettingsOpen {
                settingsTriggerButton
            }
        }
        .sheet(isPresented: $showingSettings) {
            SettingsSheet(
                savedServerURL: $savedServerURL,
                placeholderURL: Self.placeholderServerURL,
                onSaveURL: { normalized in
                    savedServerURL = normalized.absoluteString
                    webController.load(url: normalized)
                },
                onReloadPage: {
                    webController.reload(fallbackURL: activeURL)
                }
            )
            .preferredColorScheme(.dark)
        }
        .onAppear {
            if activeURL == nil {
                showingSettings = true
            }
        }
    }

    private var settingsTriggerButton: some View {
        Button {
            showingSettings = true
        } label: {
            Image(systemName: "gearshape")
                .font(.system(size: ContentLayout.settingsIconSize, weight: .medium))
                .foregroundColor(.white.opacity(ContentLayout.settingsIconOpacity))
                .frame(width: ContentLayout.settingsButtonSize, height: ContentLayout.settingsButtonSize)
                .background(Color.black.opacity(ContentLayout.settingsButtonOpacity))
                .clipShape(Circle())
                .overlay(
                    Circle()
                        .stroke(
                            Color.white.opacity(ContentLayout.settingsBorderOpacity),
                            lineWidth: ContentLayout.settingsBorderWidth
                        )
                )
        }
        .accessibilityLabel("Settings")
        .padding(.top, ContentLayout.settingsButtonPadding)
        .padding(.trailing, ContentLayout.settingsButtonPadding)
    }

    private var unconfiguredOverlay: some View {
        VStack(spacing: ContentLayout.overlaySpacing) {
            Text("Fleet Watch")
                .font(.title2.weight(.semibold))
                .foregroundColor(.white)
            Text("Set your Fleet Watch Tailscale or local server URL in Settings to connect.")
                .font(.subheadline)
                .foregroundColor(.secondary)
                .multilineTextAlignment(.center)
            Button("Open Settings") {
                showingSettings = true
            }
            .buttonStyle(.borderedProminent)
        }
        .padding(.horizontal, ContentLayout.overlayHorizontalPadding)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(FleetWatchTheme.canvasColor)
    }

    private func offlineOverlay(failure: WebLoadFailure) -> some View {
        VStack(spacing: ContentLayout.overlaySpacing) {
            Text("Fleet Watch Offline")
                .font(.title2.weight(.semibold))
                .foregroundColor(.white)
            Text(offlineGuidance(for: failure))
                .font(.subheadline)
                .foregroundColor(.secondary)
                .multilineTextAlignment(.center)
            Text(failure.message)
                .font(.footnote)
                .foregroundColor(.secondary)
                .multilineTextAlignment(.center)
            HStack(spacing: ContentLayout.buttonRowSpacing) {
                Button("Retry") {
                    webController.reload(fallbackURL: activeURL)
                }
                .buttonStyle(.borderedProminent)

                Button("Settings") {
                    showingSettings = true
                }
                .buttonStyle(.bordered)
            }
        }
        .padding(.horizontal, ContentLayout.overlayHorizontalPadding)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(FleetWatchTheme.canvasColor.opacity(ContentLayout.overlayBackdropOpacity))
    }

    private func offlineGuidance(for failure: WebLoadFailure) -> String {
        if failure.isTLSError {
            return "Check your Fleet Watch server TLS certificate, then retry."
        }
        if failure.isTailscaleHost {
            return "Turn on Tailscale on this device, then retry."
        }
        return "Retry the connection to your Fleet Watch server."
    }
}

private struct SettingsSheet: View {
    @Binding var savedServerURL: String
    let placeholderURL: String
    let onSaveURL: (URL) -> Void
    let onReloadPage: () -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var draftURL = ""
    @State private var validationMessage: String?
    @State private var updateStatusMessage: String?
    @State private var isCheckingUpdates = false

    private var appVersion: String {
        Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "Unknown"
    }

    var body: some View {
        NavigationStack {
            Form {
                Section("Server URL") {
                    TextField(placeholderURL, text: $draftURL)
                        .keyboardType(.URL)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled(true)
                        .textContentType(.URL)

                    if let validationMessage {
                        Text(validationMessage)
                            .font(.footnote)
                            .foregroundColor(.red)
                    }

                    Button("Save Server URL") {
                        saveServerURL()
                    }
                    .disabled(draftURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                }

                Section("Controls") {
                    Button {
                        onReloadPage()
                        dismiss()
                    } label: {
                        Label("Reload Page", systemImage: "arrow.clockwise")
                    }
                    .disabled(ServerURLValidator.normalizedURL(from: savedServerURL) == nil)

                    Button {
                        Task {
                            await checkForUpdates()
                        }
                    } label: {
                        HStack {
                            Label("Check Updates", systemImage: "arrow.down.circle")
                            Spacer()
                            if isCheckingUpdates {
                                ProgressView()
                            }
                        }
                    }
                    .disabled(isCheckingUpdates || ServerURLValidator.normalizedURL(from: savedServerURL) == nil)

                    if let updateStatusMessage {
                        Text(updateStatusMessage)
                            .font(.footnote)
                            .foregroundColor(.secondary)
                    }
                }

                Section("About") {
                    LabeledContent("App Version", value: appVersion)
                    LabeledContent(
                        "Connected Host",
                        value: ServerURLValidator.normalizedURL(from: savedServerURL)?.host ?? "Not configured"
                    )
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") {
                        dismiss()
                    }
                }
            }
            .onAppear {
                draftURL = savedServerURL
                validationMessage = nil
            }
        }
    }

    private func saveServerURL() {
        guard let normalized = ServerURLValidator.normalizedURL(from: draftURL) else {
            validationMessage = "Enter a valid https:// Fleet Watch URL (or local http://127.0.0.1 URL)."
            return
        }
        validationMessage = nil
        onSaveURL(normalized)
        dismiss()
    }

    @MainActor
    private func checkForUpdates() async {
        guard let baseURL = ServerURLValidator.normalizedURL(from: savedServerURL) else {
            updateStatusMessage = "Configure a valid Server URL before checking updates."
            return
        }
        isCheckingUpdates = true
        defer { isCheckingUpdates = false }

        do {
            if let manifestVersion = try await fetchVersion(from: baseURL, path: UpdateCheckPolicy.manifestPath) {
                if manifestVersion == appVersion {
                    updateStatusMessage = "Up to date (v\(appVersion))."
                } else {
                    updateStatusMessage = "Server reports v\(manifestVersion) (installed v\(appVersion)). "
                        + "Rebuild and sideload via Xcode to update."
                }
                return
            }
            if let daemonVersion = try await fetchVersion(from: baseURL, path: UpdateCheckPolicy.healthPath) {
                updateStatusMessage = "Connected to Fleet Watch server v\(daemonVersion) (app v\(appVersion)). "
                    + "Rebuild via Xcode for iOS updates."
                return
            }
            updateStatusMessage = "Server reachable, but update version is unknown."
        } catch {
            updateStatusMessage = "Update check failed: \(error.localizedDescription)"
        }
    }

    private func fetchVersion(from baseURL: URL, path: String) async throws -> String? {
        guard var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false) else {
            return nil
        }
        components.path = path
        components.query = nil
        components.fragment = nil
        guard let endpoint = components.url, ServerURLValidator.isSameOrigin(baseURL, endpoint) else {
            return nil
        }

        var request = URLRequest(url: endpoint, cachePolicy: .reloadIgnoringLocalCacheData)
        request.timeoutInterval = UpdateCheckPolicy.timeoutSeconds
        let delegate = SameOriginRedirectDelegate(trustedOrigin: baseURL)
        let (data, response) = try await URLSession.shared.data(for: request, delegate: delegate)
        guard let http = response as? HTTPURLResponse else {
            return nil
        }
        if http.statusCode == UpdateCheckPolicy.httpNotFound {
            return nil
        }
        guard http.statusCode == UpdateCheckPolicy.httpOK else {
            throw NSError(
                domain: "FleetWatchUpdateCheck",
                code: http.statusCode,
                userInfo: [NSLocalizedDescriptionKey: "HTTP \(http.statusCode)"]
            )
        }
        guard data.count <= UpdateCheckPolicy.maxResponseBytes else {
            throw NSError(
                domain: "FleetWatchUpdateCheck",
                code: UpdateCheckPolicy.responseTooLargeErrorCode,
                userInfo: [NSLocalizedDescriptionKey: "Response exceeds size limit"]
            )
        }
        let decoded = try JSONDecoder().decode(ServerVersionPayload.self, from: data)
        let version = decoded.version?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return version.isEmpty ? nil : version
    }
}
