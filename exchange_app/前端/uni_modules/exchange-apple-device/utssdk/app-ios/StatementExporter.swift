import Foundation
import UIKit

public final class StatementExporter: NSObject, UIDocumentPickerDelegate {
    private static var active: StatementExporter?
    private let folder: URL
    private let result: (String) -> Void

    private init(_ directory: URL, _ callback: @escaping (String) -> Void) {
        folder = directory
        result = callback
    }

    public static func present(_ path: String, _ filename: String, _ callback: @escaping (String) -> Void) {
        DispatchQueue.main.async {
            let fm = FileManager.default
            let source = URL(fileURLWithPath: path).standardizedFileURL.resolvingSymlinksInPath()
            let home = URL(fileURLWithPath: NSHomeDirectory()).resolvingSymlinksInPath().path + "/"
            guard active == nil, source.path.hasPrefix(home),
                  filename.range(of: #"^exchange-(ledger|trades)-[0-9-]+-[a-f0-9-]{36}\.csv$"#, options: .regularExpression) != nil,
                  let file = FileHandle(forReadingAtPath: source.path) else { callback("failed"); return }
            let header = Data([0xef, 0xbb, 0xbf]) + Data("\"账户UID\"".utf8)
            let valid = file.readData(ofLength: header.count) == header
            file.closeFile()
            guard valid else { callback("failed"); return }
            let directory = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
            do {
                try fm.createDirectory(at: directory, withIntermediateDirectories: true)
                let named = directory.appendingPathComponent(filename)
                try fm.copyItem(at: source, to: named)
                var view: UIViewController?
                if #available(iOS 13.0, *) {
                    view = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
                        .filter { $0.activationState == .foregroundActive }
                        .flatMap { $0.windows }.first { $0.isKeyWindow }?.rootViewController
                } else {
                    view = UIApplication.shared.keyWindow?.rootViewController
                }
                while let next = view?.presentedViewController { view = next }
                guard let presenter = view, presenter.viewIfLoaded?.window != nil else {
                    throw CocoaError(.fileWriteUnknown)
                }
                let picker: UIDocumentPickerViewController
                if #available(iOS 14.0, *) {
                    picker = UIDocumentPickerViewController(forExporting: [named], asCopy: true)
                } else {
                    picker = UIDocumentPickerViewController(url: named, in: .exportToService)
                }
                let session = StatementExporter(directory, callback)
                active = session
                picker.delegate = session
                picker.modalPresentationStyle = .fullScreen
                presenter.present(picker, animated: true)
            } catch {
                try? fm.removeItem(at: directory)
                callback("failed")
            }
        }
    }
    private func finish(_ status: String) {
        guard StatementExporter.active === self else { return }
        StatementExporter.active = nil
        try? FileManager.default.removeItem(at: folder)
        result(status)
    }
    public func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) { finish("cancelled") }
    public func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) {
        finish(urls.isEmpty ? "cancelled" : "saved")
    }
}
