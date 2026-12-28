# OPDShelf for iOS

This is a small native iOS app shell around the existing OPDShelf web interface. It uses `WKWebView`, so the library, reader, annotations, progress, and web-side editing continue to use the same UI and server API as Web and Linux.

## Run from Xcode

Run `npm ci --ignore-scripts && npm run build:vendor` at the repository root first. CI prepares the same bundled EPUB reader.

Open `OPDShelf.xcodeproj`, choose the `OPDShelf` scheme, and run on an iOS 17 or newer simulator/device. On first launch, enter the base address of an OPDShelf server. The app keeps the selected address and the server's web login session in the persistent WebKit data store. Use HTTPS for servers outside the local network.

## Offline shelf

Use 保存到离线书架 in a server book’s file details or import a PDF/EPUB from Files in 离线书架. Local imports stay on the device. Offline copies are scoped to the configured server URL and remain available after logout; swipe to remove a copy and its pending position. Use the offline shelf button on a connection error. PDFKit restores physical pages; the bundled EPUB reader restores CFI positions (48 MiB file limit, approximate percentages). Server copies sync positions through the signed-in web view on opening /admin, closing a reader, or tapping 同步阅读进度. Reconnect and retry if offline. Notes, highlights, and metadata editing require the online web reader.

The server must be reachable for web features. Upload/import is provided by the existing web panel's file picker. Reading, notes, highlights, and progress use the server and the capabilities currently available in the web client.

## Build with GitHub Actions

The `iOS build` workflow runs on GitHub's macOS runner:

- `opdshelf-ios-simulator` contains an unsigned simulator build (`opdshelf-ios-simulator.zip`).
- `opdshelf-ios-ipa` contains a signed, App Store Connect distribution IPA (`OPDShelf.ipa`). This job runs on pushes and manual runs, but is skipped for pull requests.

To enable the IPA job, add these repository or environment Actions secrets under **Settings > Secrets and variables > Actions**:

| Secret | Value |
| --- | --- |
| `IOS_DISTRIBUTION_CERTIFICATE_P12_BASE64` | Base64-encoded Apple Distribution `.p12` certificate, including its private key |
| `IOS_DISTRIBUTION_CERTIFICATE_PASSWORD` | Password for that `.p12` |
| `IOS_APP_STORE_PROFILE_BASE64` | Base64-encoded App Store provisioning profile for `io.github.danielpereod.opdshelf.ios` |
| `IOS_TEAM_ID` | Apple Developer Team ID |

The certificate and profile must belong to the same team. The profile must match the app bundle ID and include the distribution certificate. The workflow installs them only on the ephemeral runner, archives the Release app, exports the IPA, and uploads it as an Actions artifact for 14 days. Start it from **Actions > iOS build > Run workflow**, or push a change to `main`/`beta` under `ios/`.

If signing secrets are absent or mismatched, the IPA job reports the missing/invalid signing setup; the simulator job is independent and still produces its artifact. The IPA is for App Store Connect/TestFlight distribution and is not an ad hoc install package.
