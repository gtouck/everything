import Foundation
import MacEverythingKit

/// 进程内假 daemon：bind 一个临时 Unix socket，accept 一条连接，读掉请求帧，
/// 按 batches 回多批响应（末批 done=true）。
/// truncateAfterFirstFrame=true 时写完第一批就关连接，用于测 EOF。
final class FakeDaemon {
    let path: String
    private let listenFd: Int32
    private let batches: [[String]]
    private let truncate: Bool

    init(batches: [[String]], truncateAfterFirstFrame: Bool = false) throws {
        self.batches = batches
        self.truncate = truncateAfterFirstFrame
        self.path = "/tmp/me-test-\(UUID().uuidString).sock"   // 短路径，远低于 104
        unlink(path)

        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw DaemonError.io }
        self.listenFd = fd

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        _ = path.withCString { src in
            withUnsafeMutablePointer(to: &addr.sun_path) { dst in
                dst.withMemoryRebound(to: CChar.self, capacity: 104) { strcpy($0, src) }
            }
        }
        let size = socklen_t(MemoryLayout<sockaddr_un>.size)
        let bound = withUnsafePointer(to: &addr) { p in
            p.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, size) }
        }
        guard bound == 0 else { close(fd); throw DaemonError.io }
        guard listen(fd, 4) == 0 else { close(fd); throw DaemonError.io }

        let cfd = fd, cbatches = batches, ctrunc = truncate
        DispatchQueue.global().async { FakeDaemon.serve(cfd, cbatches, ctrunc) }
    }

    func stop() {
        close(listenFd)
        unlink(path)
    }

    private struct WireFileItem: Encodable {
        let path: String
        let size: UInt64
        let mtime: Int64
        let is_dir: Bool
    }

    private struct WireResponse: Encodable {
        let items: [WireFileItem]
        let done: Bool
    }

    private static func serve(_ listenFd: Int32, _ batches: [[String]], _ truncate: Bool) {
        let conn = accept(listenFd, nil, nil)
        guard conn >= 0 else { return }
        defer { close(conn) }

        // 客户端取消时会先关连接；server 续写会 EPIPE 而非 SIGPIPE，避免杀掉自检进程
        var nosigpipe: Int32 = 1
        setsockopt(conn, SOL_SOCKET, SO_NOSIGPIPE, &nosigpipe, socklen_t(MemoryLayout<Int32>.size))

        // 读请求帧：4 字节大端长度 + body（读掉即可）
        guard let lenData = readN(conn, 4) else { return }
        let n = lenData.withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }.bigEndian
        _ = readN(conn, Int(n))

        for (i, paths) in batches.enumerated() {
            let done = (i == batches.count - 1)
            let wireItems = paths.map { WireFileItem(path: $0, size: 0, mtime: 0, is_dir: false) }
            let body = try! JSONEncoder().encode(WireResponse(items: wireItems, done: done))
            var prefix = UInt32(body.count).bigEndian
            let prefixData = withUnsafeBytes(of: &prefix) { Data($0) }
            _ = writeAll(conn, prefixData)
            _ = writeAll(conn, body)
            if truncate && i == 0 { return }   // 提前关连接，制造 EOF
        }
    }

    private static func readN(_ fd: Int32, _ count: Int) -> Data? {
        var buf = Data(count: count)
        let ok = buf.withUnsafeMutableBytes { (raw: UnsafeMutableRawBufferPointer) -> Bool in
            var got = 0
            let base = raw.baseAddress!
            while got < count {
                let r = read(fd, base + got, count - got)
                if r > 0 { got += r; continue }
                if r == 0 { return false }
                if errno == EINTR { continue }
                return false
            }
            return true
        }
        return ok ? buf : nil
    }

    @discardableResult
    private static func writeAll(_ fd: Int32, _ data: Data) -> Bool {
        data.withUnsafeBytes { (raw: UnsafeRawBufferPointer) -> Bool in
            var sent = 0
            let base = raw.baseAddress!
            while sent < data.count {
                let w = write(fd, base + sent, data.count - sent)
                if w > 0 { sent += w; continue }
                if w < 0 && errno == EINTR { continue }
                return false
            }
            return true
        }
    }
}
