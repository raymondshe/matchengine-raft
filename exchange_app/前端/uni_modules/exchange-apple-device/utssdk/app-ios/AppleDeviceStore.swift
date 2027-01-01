import Foundation
import Security
import CommonCrypto

public enum AppleDeviceStore {
    private enum Failure: Error { case unavailable }
    private static let service = "exchange.pro.customer.session.v1"
    private static let lock = NSLock()
    private static var ready = Set<String>()
    private static let spki = Data([
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01,
        0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00
    ])

    private static func keyTag(_ scope: String) -> Data {
        Data(("exchange.pro.customer.sign.v1." + scope).utf8)
    }

    private static func keyQuery(_ scope: String) -> [CFString: Any] {
        [kSecClass: kSecClassKey, kSecAttrKeyClass: kSecAttrKeyClassPrivate,
         kSecAttrKeyType: kSecAttrKeyTypeECSECPrimeRandom,
         kSecAttrApplicationTag: keyTag(scope)]
    }

    private static func sessionQuery(_ scope: String) -> [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: service,
         kSecAttrAccount: scope, kSecAttrSynchronizable: false]
    }

    private static func delete(_ query: [CFString: Any]) throws {
        let status = SecItemDelete(query as CFDictionary)
        guard status == errSecSuccess || status == errSecItemNotFound else { throw Failure.unavailable }
    }

    // Keychain items can survive uninstall. A marker in the installation's
    // non-backed-up container controls when this backend may reuse its key.
    private static func prepare(_ scope: String) throws {
        guard scope.utf8.count == 64,
              scope.utf8.allSatisfy({ (48...57).contains($0) || (97...102).contains($0) })
        else { throw Failure.unavailable }
        if ready.contains(scope) { return }
        let files = FileManager.default
        var directory = try files.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                      appropriateFor: nil, create: true)
            .appendingPathComponent("ExchangeDeviceKeys", isDirectory: true)
        try files.createDirectory(at: directory, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try directory.setResourceValues(values)
        let marker = directory.appendingPathComponent(scope)
        let version = Data([1])
        do {
            guard try Data(contentsOf: marker) == version else { throw Failure.unavailable }
        } catch let error as NSError where error.domain == NSCocoaErrorDomain && error.code == NSFileReadNoSuchFileError {
            try delete(sessionQuery(scope))
            try delete(keyQuery(scope))
            try version.write(to: marker, options: [.atomic, .completeFileProtection])
        }
        ready.insert(scope)
    }

    private static func scoped<T>(_ scope: String, _ action: () throws -> T) throws -> T {
        lock.lock()
        defer { lock.unlock() }
        try prepare(scope)
        return try action()
    }

    private static func privateKey(_ scope: String) throws -> SecKey {
        var query = keyQuery(scope)
        query[kSecReturnRef] = true
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        if status == errSecSuccess, let item = item, CFGetTypeID(item) == SecKeyGetTypeID() {
            return item as! SecKey
        }
        guard status == errSecItemNotFound else { throw Failure.unavailable }
        var storage: [CFString: Any] = [kSecAttrIsPermanent: true, kSecAttrApplicationTag: keyTag(scope)]
        var attributes: [CFString: Any] = [kSecAttrKeyType: kSecAttrKeyTypeECSECPrimeRandom,
                                           kSecAttrKeySizeInBits: 256]
        #if targetEnvironment(simulator)
        storage[kSecAttrAccessible] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        #else
        guard let access = SecAccessControlCreateWithFlags(nil, kSecAttrAccessibleWhenUnlockedThisDeviceOnly,
                                                           .privateKeyUsage, nil)
        else { throw Failure.unavailable }
        attributes[kSecAttrTokenID] = kSecAttrTokenIDSecureEnclave
        storage[kSecAttrAccessControl] = access
        #endif
        attributes[kSecPrivateKeyAttrs] = storage
        guard let key = SecKeyCreateRandomKey(attributes as CFDictionary, nil) else { throw Failure.unavailable }
        return key
    }

    public static func publicKey(_ scope: String) -> String? {
        try? scoped(scope) {
            guard let publicKey = SecKeyCopyPublicKey(try privateKey(scope)),
                  let raw = SecKeyCopyExternalRepresentation(publicKey, nil) as Data?,
                  raw.count == 65, raw.first == 4 else { throw Failure.unavailable }
            return (spki + raw).base64EncodedString()
        }
    }

    public static func signature(_ scope: String, _ message: String) -> String? {
        guard message.hasPrefix("exchange-device-proof-v1\n") else { return nil }
        return try? scoped(scope) {
            guard let signature = SecKeyCreateSignature(try privateKey(scope), .ecdsaSignatureMessageX962SHA256,
                                                        Data(message.utf8) as CFData, nil) as Data?
            else { throw Failure.unavailable }
            return signature.base64EncodedString()
        }
    }

    private static func validToken(_ token: String) -> Bool {
        token.utf8.count == 72 && token.utf8.allSatisfy { $0 == 45 || (48...57).contains($0) || (97...102).contains($0) }
    }

    private static func storedSession(_ scope: String) throws -> String {
        var query = sessionQuery(scope)
        query[kSecReturnData] = true
        var item: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &item)
        if status == errSecItemNotFound { return "" }
        guard status == errSecSuccess, let data = item as? Data,
              let token = String(data: data, encoding: .utf8), validToken(token)
        else { throw Failure.unavailable }
        return token
    }

    public static func readSession(_ scope: String) -> String? {
        try? scoped(scope) { try storedSession(scope) }
    }

    public static func writeSession(_ scope: String, _ token: String) -> Bool {
        guard validToken(token) else { return false }
        return (try? scoped(scope) {
            let match = sessionQuery(scope)
            let value: [CFString: Any] = [kSecValueData: Data(token.utf8), kSecAttrAccessible: kSecAttrAccessibleWhenUnlockedThisDeviceOnly]
            let status = SecItemUpdate(match as CFDictionary, value as CFDictionary)
            if status == errSecItemNotFound {
                return SecItemAdd(match.merging(value) { _, new in new } as CFDictionary, nil) == errSecSuccess
            }
            return status == errSecSuccess
        }) ?? false
    }

    public static func deleteSession(_ scope: String, _ expected: String) -> Bool {
        (try? scoped(scope) {
            let current = try storedSession(scope)
            if current.isEmpty { return true }
            guard current == expected else { return false }
            try delete(sessionQuery(scope))
            return true
        }) ?? false
    }

    public static func imageHash(_ path: String) -> String? {
        let url = path.hasPrefix("/") ? URL(fileURLWithPath: path) : URL(string: path)
        guard let url = url, url.isFileURL, (url.host ?? "").isEmpty || url.host == "localhost",
              let stream = InputStream(url: url) else { return nil }
        stream.open()
        defer { stream.close() }
        var buffer = [UInt8](repeating: 0, count: 64 * 1024)
        var context = CC_SHA256_CTX()
        var total = 0
        CC_SHA256_Init(&context)
        while true {
            let size = stream.read(&buffer, maxLength: buffer.count)
            guard size >= 0 else { return nil }
            if size == 0 { break }
            total += size
            guard total <= 4 * 1024 * 1024 else { return nil }
            CC_SHA256_Update(&context, buffer, CC_LONG(size))
        }
        guard total > 0 else { return nil }
        var digest = [UInt8](repeating: 0, count: Int(CC_SHA256_DIGEST_LENGTH))
        CC_SHA256_Final(&digest, &context)
        return digest.map { String(format: "%02x", $0) }.joined()
    }
}
