// Local release tool only. Never include a private key in the operator or in CI.
import Foundation
import Security
import CryptoKit

func stop(_ text: String) -> Never {
    FileHandle.standardError.write(Data((text + "\n").utf8))
    exit(1)
}
let args = CommandLine.arguments
let query: [String:Any] = [
    kSecClass as String: kSecClassGenericPassword,
    kSecAttrService as String: "NPN Native Release Signing v1",
    kSecAttrAccount as String: "publisher-ed25519"
]
func publisher() throws -> Curve25519.Signing.PrivateKey {
    var request = query
    request[kSecReturnData as String] = true
    var item: CFTypeRef?
    let status = SecItemCopyMatching(request as CFDictionary, &item)
    if status == errSecItemNotFound && args.count == 2 && args[1] == "init" {
        let key = Curve25519.Signing.PrivateKey()
        var insert = query
        insert[kSecValueData as String] = key.rawRepresentation
        insert[kSecAttrAccessible as String] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        guard SecItemAdd(insert as CFDictionary, nil) == errSecSuccess else { stop("Cannot store publisher key") }
        return key
    }
    guard status == errSecSuccess, let bytes = item as? Data else { stop("Publisher key unavailable") }
    return try Curve25519.Signing.PrivateKey(rawRepresentation: bytes)
}
let key = try publisher()
let pin = key.publicKey.rawRepresentation.base64EncodedString()
if args.count == 2 && args[1] == "init" { print(pin); exit(0) }
guard args.count == 5 else { stop("Usage: publisher VERSION TARGET BINARY OUTPUT_FOLDER") }
let here = URL(fileURLWithPath: args[0]).deletingLastPathComponent()
let expected = try String(contentsOf: here.appendingPathComponent("publisher.pub"), encoding: .utf8)
guard expected.trimmingCharacters(in: .whitespacesAndNewlines) == pin else { stop("Unexpected release key") }
let version=args[1], target=args[2]
guard version.range(of:"^[0-9]+[.][0-9]+[.][0-9]+$", options:.regularExpression) != nil,
      target.range(of:"^[a-z0-9_-]+$", options:.regularExpression) != nil else { stop("Invalid version or target") }
let payload = try Data(contentsOf: URL(fileURLWithPath: args[3]))
let digest = SHA256.hash(data:payload).map{String(format:"%02x",$0)}.joined()
let signature = try key.signature(for: Data("npn-native-v1\n\(target)\n\(version)\n\(digest)\n".utf8))
let meta = ["target":target, "version":version, "sha256":digest, "signature":signature.base64EncodedString()]
let folder = URL(fileURLWithPath:args[4], isDirectory:true)
try FileManager.default.createDirectory(at:folder,withIntermediateDirectories:true)
let stem = "npn-" + target
try payload.write(to:folder.appendingPathComponent(stem+"-"+version+".bin"), options:.atomic)
try JSONEncoder().encode(meta).write(to:folder.appendingPathComponent(stem+".json"),options:.atomic)
print("Signed \(version) for \(target) · SHA-256 \(digest)")
