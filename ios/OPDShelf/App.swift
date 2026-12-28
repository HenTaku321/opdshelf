import SwiftUI
import WebKit

@main
struct OPDShelfApp: App {
    @AppStorage("serverURL") private var serverURL = ""

    var body: some Scene {
        WindowGroup {
            if let url = normalizedServerURL(serverURL) {
                ConnectedShelf(server: url) { serverURL = "" }.id(url)
            } else {
                ServerSetupView(serverURL: $serverURL)
            }
        }
    }
}

func normalizedServerURL(_ raw: String) -> URL? {
    let value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !value.isEmpty,
          let components = URLComponents(string: value.contains("://") ? value : "https://" + value),
          let scheme = components.scheme?.lowercased(),
          scheme == "https" || scheme == "http",
          let host = components.host, !host.isEmpty,
          components.user == nil, components.password == nil,
          let url = components.url else { return nil }
    return url.path.isEmpty || url.path == "/" ? url.appendingPathComponent("admin") : url
}

private struct ServerSetupView: View {
    @Binding var serverURL: String
    @State private var address = ""
    @State private var error: String?

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField("https://books.example.com", text: $address)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .keyboardType(.URL)
                        .textContentType(.URL)
                        .accessibilityLabel("OPDShelf server address")
                    if let error { Text(error).foregroundStyle(.red) }
                } header: {
                    Text("服务器地址")
                } footer: {
                    Text("输入你的 OPDShelf 服务器地址。登录和书架数据由服务器管理。")
                }
                Section {
                    Button("连接") { connect() }
                        .frame(maxWidth: .infinity, alignment: .center)
                        .fontWeight(.semibold)
                }
            }
            .navigationTitle("OPDShelf")
            .onAppear { address = serverURL }
        }
    }

    private func connect() {
        guard let url = normalizedServerURL(address) else {
            error = "请输入有效的 HTTP 或 HTTPS 服务器地址。"
            return
        }
        serverURL = url.absoluteString.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        error = nil
    }
}

private struct ConnectedShelf: View {
    @StateObject private var shelf: OfflineShelf
    let change: () -> Void
    init(server: URL, change: @escaping () -> Void) {
        _shelf = StateObject(wrappedValue: OfflineShelf(server: server))
        self.change = change
    }
    var body: some View {
        NavigationStack {
            ShelfWebView(serverURL: shelf.server, shelf: shelf, changeServer: change)
                .ignoresSafeArea(.container, edges: .bottom)
                .toolbar {
                    ToolbarItem(placement: .topBarLeading) {
                        Button("离线书架") { shelf.showing = true }
                    }
                    ToolbarItem(placement: .topBarTrailing) {
                        Menu {
                            Button("重新连接") { shelf.web?.load(URLRequest(url: shelf.server)) }
                            Button("更改服务器", action: change)
                        } label: { Image(systemName: "ellipsis.circle") }
                    }
                }
                .sheet(isPresented: $shelf.showing) { OfflineLibrary(shelf: shelf) }
        }
    }
}

private struct ShelfWebView: UIViewRepresentable {

    let serverURL: URL
    let shelf: OfflineShelf
    let changeServer: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator(serverURL: serverURL, shelf: shelf) }

    func makeUIView(context: Context) -> WKWebView {
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .default()
        configuration.applicationNameForUserAgent = "OPDShelf-iOS"
        let webView = WKWebView(frame: .zero, configuration: configuration)
        shelf.web = webView
        webView.navigationDelegate = context.coordinator
        webView.uiDelegate = context.coordinator
        webView.allowsBackForwardNavigationGestures = true
        webView.scrollView.contentInsetAdjustmentBehavior = .automatic
        webView.load(URLRequest(url: serverURL))
        context.coordinator.webView = webView
        return webView
    }

    func updateUIView(_ webView: WKWebView, context: Context) {
        context.coordinator.changeServer = changeServer
        guard context.coordinator.serverURL.absoluteString != serverURL.absoluteString else { return }
        context.coordinator.serverURL = serverURL
        webView.load(URLRequest(url: serverURL))
    }

    @MainActor final class Coordinator: NSObject, WKNavigationDelegate, WKUIDelegate {
        var serverURL: URL
        weak var webView: WKWebView?
        var changeServer: (() -> Void)?

        let shelf: OfflineShelf
        init(serverURL: URL, shelf: OfflineShelf) { self.serverURL = serverURL; self.shelf = shelf }

        func webView(_ webView: WKWebView, navigationAction: WKNavigationAction, didBecome download: WKDownload) {
            download.delegate = shelf
            shelf.message = "正在下载…"
            shelf.showing = true
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            if webView.url?.path == "/admin" { Task { await shelf.sync() } }
        }

        func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            guard let url = navigationAction.request.url,
                  let scheme = url.scheme?.lowercased() else {
                decisionHandler(.cancel)
                return
            }
            if scheme == "http" || scheme == "https" {
                if sameOrigin(url, serverURL) {
                    if navigationAction.navigationType == .linkActivated && url.path.hasPrefix("/download/") && url.query == "offline=1" {
                        decisionHandler(.download)
                    } else { decisionHandler(.allow) }
                } else {
                    UIApplication.shared.open(url)
                    decisionHandler(.cancel)
                }
            } else {
                decisionHandler(.cancel)
            }
        }

        func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
            showLoadError(error.localizedDescription)
        }

        func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
            showLoadError(error.localizedDescription)
        }

        private func showLoadError(_ message: String) {
            guard let webView,
                  (webView.url).map({ sameOrigin($0, serverURL) }) ?? true else { return }
            guard !shelf.showing else { return }
            let alert = UIAlertController(title: "无法连接 OPDShelf", message: message, preferredStyle: .alert)
            alert.addAction(UIAlertAction(title: "离线书架", style: .default) { [weak self] _ in self?.shelf.showing = true })
            alert.addAction(UIAlertAction(title: "重试", style: .default) { [weak webView] _ in webView?.load(URLRequest(url: self.serverURL)) })
            alert.addAction(UIAlertAction(title: "更改服务器", style: .default) { [weak self] _ in self?.changeServer?() })
            webView.findViewController()?.present(alert, animated: true)
        }


    }
}

private extension UIView {
    func findViewController() -> UIViewController? {
        var responder: UIResponder? = self
        while let current = responder {
            if let controller = current as? UIViewController { return controller }
            responder = current.next
        }
        return nil
    }
}
