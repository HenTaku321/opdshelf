# OPDShelf for iOS

This is a small native iOS app shell around the existing OPDShelf web interface. It uses `WKWebView`, so the library, reader, annotations, progress, and web-side editing continue to use the same UI and server API as Web and Linux.

## Run from Xcode

Run `npm ci --ignore-scripts && npm run build:vendor` at the repository root first. CI prepares the same bundled EPUB reader.

Open `OPDShelf.xcodeproj`, choose the `OPDShelf` scheme, and run on an iOS 16.4 or newer simulator/device supported by your Xcode version. On first launch, enter the base address of an OPDShelf server. The app keeps the selected address and the server's web login session in the persistent WebKit data store. Use HTTPS for servers outside the local network.

## Offline shelf

Use 保存到离线书架 in a server book’s file details or import a PDF/EPUB from Files in 离线书架. Local imports stay on the device. Offline copies are scoped to the configured server URL and remain available after logout; swipe to remove a copy and its pending position. Use the offline shelf button on a connection error. PDFKit restores physical pages; the bundled EPUB reader restores CFI positions (48 MiB file limit, approximate percentages). Server copies sync positions through the signed-in web view on opening /admin, closing a reader, or tapping 同步阅读进度. Reconnect and retry if offline. Notes, highlights, and metadata editing require the online web reader.

The server must be reachable for web features. Upload/import is provided by the existing web panel's file picker. Reading, notes, highlights, and progress use the server and the capabilities currently available in the web client.

## Build with GitHub Actions

The `iOS unsigned IPA` workflow builds a Release app for arm64 devices with a minimum deployment target of iOS 16.4. It checks the built app's minimum OS version and architecture before publishing `OPDShelf-unsigned.ipa` in the `opdshelf-ios-unsigned` artifact. Sign the IPA before installing it on a device.
