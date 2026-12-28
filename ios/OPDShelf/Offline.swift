import SwiftUI
import WebKit
import PDFKit
import CryptoKit
import UniformTypeIdentifiers

struct LocalBook: Identifiable, Codable {
    let id: UUID
    let title: String
    let ext: String
    let document: String
    var remote: Bool
    var page = 1
    var cfi = ""
    var fraction = 0.0
    var changed = 0
    var dirty = false
}

@MainActor
final class OfflineShelf: NSObject, ObservableObject {
    @Published var books: [LocalBook] = []
    @Published var message = ""
    @Published var showing = false
    @Published var syncing = false
    weak var web: WKWebView?
    let server: URL
    let folder: URL
    private var transfers: [ObjectIdentifier: (URL, String)] = [:]
    private var index: URL { folder.appendingPathComponent("index.json") }
    private var writable = true

    init(server: URL) {
        self.server = server
        let key = SHA256.hash(data: Data(server.absoluteString.utf8)).map { String(format: "%02x", $0) }.joined()
        folder = URL.applicationSupportDirectory.appendingPathComponent(key, isDirectory: true)
        super.init()
        do {
            try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
            if FileManager.default.fileExists(atPath: index.path) {
                books = try JSONDecoder().decode([LocalBook].self, from: Data(contentsOf: index))
            }
        } catch { writable = false; message = error.localizedDescription }
    }

    func url(_ book: LocalBook) -> URL {
        folder.appendingPathComponent(book.id.uuidString).appendingPathExtension(book.ext)
    }

    private func persist() {
        guard writable else { return }
        do { try JSONEncoder().encode(books).write(to: index, options: .atomic) }
        catch { message = error.localizedDescription }
    }

    func remove(_ book: LocalBook) {
        do {
            try FileManager.default.removeItem(at: url(book))
            books.removeAll { $0.id == book.id }
            persist()
        } catch { message = error.localizedDescription }
    }

    func add(_ source: URL, title: String, remote: Bool) throws {
        guard writable else { throw CocoaError(.fileWriteUnknown) }
        let ext = source.pathExtension.lowercased()
        let handle = try FileHandle(forReadingFrom: source)
        defer { try? handle.close() }
        let size = try handle.seekToEnd()
        try handle.seek(toOffset: 0)
        let header = try handle.read(upToCount: 5) ?? Data()
        if ext == "pdf" {
            guard (PDFDocument(url: source)?.pageCount ?? 0) > 0 else { throw CocoaError(.fileReadCorruptFile) }
        } else {
            guard ["epub", "kepub"].contains(ext), header.starts(with: [80,75]) else { throw CocoaError(.fileReadCorruptFile) }
            guard size <= 48 * 1024 * 1024 else { throw CocoaError(.fileReadTooLarge) }
        }
        // Same sparse document identifier as progress::partial_md5; not a content checksum.
        var digest = Insecure.MD5()
        let offsets: [UInt64] = [0] + (0...10).map { UInt64(1024) << (2 * $0) }
        for offset in offsets where offset < size {
            try handle.seek(toOffset: offset)
            digest.update(data: try handle.read(upToCount: 1024) ?? Data())
        }
        let document = digest.finalize().map { String(format: "%02x", $0) }.joined()
        let book = LocalBook(id: UUID(), title: title, ext: ext, document: document, remote: remote)
        try FileManager.default.copyItem(at: source, to: url(book))
        books.insert(book, at: 0)
        message = "已保存：" + title
        persist()
    }

    func position(_ id: UUID, page: Int, cfi: String, fraction: Double) {
        guard let i = books.firstIndex(where: { $0.id == id }),
              books[i].page != page || books[i].cfi != cfi else { return }
        books[i].page = page
        books[i].cfi = cfi
        books[i].fraction = min(1, max(0, fraction))
        books[i].changed = Int(Date().timeIntervalSince1970)
        books[i].dirty = books[i].remote
        persist()
    }

    func sync() async {
        guard !syncing, books.contains(where: { $0.remote }) else { return }
        guard let web, let current = web.url, sameOrigin(current, server) else {
            message = "请联网并重新连接服务器，未同步的进度会保留在本机"
            return
        }
        syncing = true
        defer { syncing = false }
        let defaults = UserDefaults.standard
        let device = defaults.string(forKey: "readerDevice") ?? UUID().uuidString
        defaults.set(device, forKey: "readerDevice")
        for book in books where book.remote {
            do {
                let payload: [String: Any] = ["device": "iOS", "device_id": device,
                    "progress": book.ext == "pdf" ? String(book.page) : "", "percentage": book.fraction,
                    "cfi": book.cfi, "timestamp": book.changed, "sent_at": Int(Date().timeIntervalSince1970)]
                let value = try await web.callAsyncJavaScript("""
                    if (location.origin !== new URL(originURL).origin) throw Error('Origin changed');
                    const response = await fetch('/api/progress/' + doc, {
                      method: dirty ? 'PUT' : 'GET', headers: {'content-type':'application/json'},
                      body: dirty ? JSON.stringify(payload) : undefined, cache: 'no-store', redirect: 'error'
                    });
                    if (!response.ok) throw Error('HTTP ' + response.status);
                    return (await response.json()).current;
                    """, arguments: ["originURL": server.absoluteString, "doc": book.document, "dirty": book.dirty, "payload": payload], in: nil, in: .defaultClient)
                guard let record = value as? [String: Any], let i = books.firstIndex(where: { $0.id == book.id }),
                      books[i].changed == book.changed, books[i].page == book.page, books[i].cfi == book.cfi else { continue }
                books[i].page = max(1, Int(record["progress"] as? String ?? "") ?? 1)
                books[i].cfi = record["cfi"] as? String ?? ""
                books[i].fraction = record["percentage"] as? Double ?? 0
                books[i].dirty = false
                persist()
            } catch { message = "同步未完成，请联网登录后重试"; return }
        }
        message = "已同步服务器书籍的阅读进度"
    }
}

func sameOrigin(_ a: URL, _ b: URL) -> Bool {
    a.scheme?.lowercased() == b.scheme?.lowercased() && a.host?.lowercased() == b.host?.lowercased() && a.port == b.port
}

extension OfflineShelf: WKDownloadDelegate {
    func download(_ download: WKDownload, decideDestinationUsing response: URLResponse, suggestedFilename: String,
                  completionHandler: @escaping (URL?) -> Void) {
        guard let url = response.url, sameOrigin(url, server), (response as? HTTPURLResponse)?.statusCode == 200,
              ["pdf", "epub", "kepub"].contains((suggestedFilename as NSString).pathExtension.lowercased()) else {
            message = "下载失败，请检查登录状态和文件格式"; completionHandler(nil); return
        }
        let temp = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
            .appendingPathExtension((suggestedFilename as NSString).pathExtension)
        transfers[ObjectIdentifier(download)] = (temp, suggestedFilename)
        completionHandler(temp)
    }
    func downloadDidFinish(_ download: WKDownload) {
        guard let (temp, title) = transfers.removeValue(forKey: ObjectIdentifier(download)) else { return }
        defer { try? FileManager.default.removeItem(at: temp) }
        do { try add(temp, title: title, remote: true); Task { await sync() } }
        catch { message = error.localizedDescription }
    }
    func download(_ download: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        if let (temp, _) = transfers.removeValue(forKey: ObjectIdentifier(download)) { try? FileManager.default.removeItem(at: temp) }
        message = error.localizedDescription
    }
}

struct OfflineLibrary: View {
    @ObservedObject var shelf: OfflineShelf
    @State private var picking = false
    @State private var reading: LocalBook?
    @State private var removing: LocalBook?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                Section {
                    Button("从文件导入 PDF / EPUB") { picking = true }
                    Button(shelf.syncing ? "同步中…" : "同步阅读进度") { Task { await shelf.sync() } }
                        .disabled(shelf.syncing)
                    if !shelf.message.isEmpty { Text(shelf.message).font(.caption) }
                } footer: {
                    Text("从文件导入的书仅保存在本机。服务器书籍可从网页详情保存。EPUB 限 48 MiB。")
                }
                ForEach(shelf.books) { book in
                    Button {
                        reading = book
                    } label: {
                        VStack(alignment: .leading) {
                            Text(book.title)
                            Text((book.remote ? (book.dirty ? "待同步" : "服务器") : "本机") + " · " + book.fraction.formatted(.percent.precision(.fractionLength(0))))
                                .foregroundStyle(.secondary).font(.caption)
                        }
                    }
                    .disabled(shelf.syncing)
                    .swipeActions { Button("移除", role: .destructive) { removing = book } }
                }
            }
            .navigationTitle("离线书架")
            .toolbar { Button("完成") { dismiss() } }
            .confirmationDialog("移除本机副本及尚未同步的进度？", isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } }), titleVisibility: .visible, presenting: removing) { book in
                Button("移除", role: .destructive) { shelf.remove(book) }
            }
            .fileImporter(isPresented: $picking, allowedContentTypes: [.pdf, UTType(filenameExtension: "epub") ?? .data]) { result in
                do {
                    let source = try result.get()
                    let scoped = source.startAccessingSecurityScopedResource()
                    defer { if scoped { source.stopAccessingSecurityScopedResource() } }
                    try shelf.add(source, title: source.lastPathComponent, remote: false)
                } catch { shelf.message = error.localizedDescription }
            }
            .fullScreenCover(item: $reading, onDismiss: { Task { await shelf.sync() } }) { book in
                NavigationStack {
                    Group {
                        if book.ext == "pdf" {
                            LocalPDF(url: shelf.url(book), page: book.page) { page, count in
                                shelf.position(book.id, page: page, cfi: "", fraction: Double(page) / Double(count))
                            }
                        } else {
                            LocalEPUB(url: shelf.url(book), cfi: book.cfi) { cfi, fraction in
                                shelf.position(book.id, page: 1, cfi: cfi, fraction: fraction)
                            }
                        }
                    }
                    .navigationTitle(book.title).navigationBarTitleDisplayMode(.inline)
                    .toolbar { Button("关闭") { reading = nil } }
                }
            }
        }
    }
}

private struct LocalPDF: UIViewRepresentable {
    let url: URL
    let page: Int
    let save: (Int, Int) -> Void
    @MainActor final class Coordinator: NSObject {
        var save: ((Int, Int) -> Void)?
        @objc func changed(_ note: Notification) {
            guard let view = note.object as? PDFView, let doc = view.document, let current = view.currentPage else { return }
            let index = doc.index(for: current)
            if index < doc.pageCount { save?(index + 1, doc.pageCount) }
        }
    }
    func makeCoordinator() -> Coordinator { Coordinator() }
    func makeUIView(context: Context) -> PDFView {
        let view = PDFView()
        view.document = PDFDocument(url: url)
        view.autoScales = true
        if let doc = view.document, doc.pageCount > 0, let start = doc.page(at: min(page, doc.pageCount) - 1) { view.go(to: start) }
        context.coordinator.save = save
        NotificationCenter.default.addObserver(context.coordinator, selector: #selector(Coordinator.changed(_:)), name: .PDFViewPageChanged, object: view)
        return view
    }
    func updateUIView(_ view: PDFView, context: Context) {}
}

private struct LocalEPUB: UIViewRepresentable {
    let url: URL
    let cfi: String
    let save: (String, Double) -> Void
    func makeCoordinator() -> Coordinator { Coordinator(self) }
    func makeUIView(context: Context) -> WKWebView {
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.userContentController.add(context.coordinator, name: "position")
        let view = WKWebView(frame: .zero, configuration: config)
        view.navigationDelegate = context.coordinator
        if let html = Bundle.main.url(forResource: "Offline", withExtension: "html") {
            view.loadFileURL(html, allowingReadAccessTo: html.deletingLastPathComponent())
        }
        return view
    }
    func updateUIView(_ view: WKWebView, context: Context) {}
    @MainActor final class Coordinator: NSObject, WKNavigationDelegate, WKScriptMessageHandler {
        let reader: LocalEPUB
        init(_ reader: LocalEPUB) { self.reader = reader }
        func webView(_ view: WKWebView, decidePolicyFor action: WKNavigationAction, decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            let url = action.request.url
            let allowed = action.targetFrame?.isMainFrame == true
                ? url == Bundle.main.url(forResource: "Offline", withExtension: "html")
                : ["about", "blob", "data"].contains(url?.scheme ?? "")
            decisionHandler(allowed ? .allow : .cancel)
        }
        func webView(_ view: WKWebView, didFinish navigation: WKNavigation!) {
            Task {
                do {
                    let data = try Data(contentsOf: reader.url, options: .mappedIfSafe)
                    _ = try await view.callAsyncJavaScript("return await openBook(data, cfi)", arguments: ["data": data.base64EncodedString(), "cfi": reader.cfi], in: nil, in: .page)
                } catch { view.evaluateJavaScript("document.body.textContent='无法打开此 EPUB'", completionHandler: nil) }
            }
        }
        func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
            guard message.frameInfo.isMainFrame, let pos = message.body as? [String: Any],
                  let cfi = pos["cfi"] as? String, cfi.hasPrefix("epubcfi("), cfi.count < 4096,
                  let fraction = pos["fraction"] as? Double, fraction.isFinite else { return }
            reader.save(cfi, fraction)
        }
    }
}
