import Foundation

public final class DaemonClient: FileQuerying, Sendable {
    public let socketPath: String

    public init(socketPath: String) {
        self.socketPath = socketPath
    }

    public func query(_ req: SearchRequest,
                      isCancelled: () -> Bool,
                      onBatch: ([FileItem]) -> Void) throws {
        let fd = try connectSocket()
        defer { close(fd) }

        // 发请求：u32 大端长度 + JSON 体（外部标签编码，与 Rust ipc::Request 对齐）
        let body = try JSONEncoder().encode(WireRequest.search(req))
        var prefix = UInt32(body.count).bigEndian
        let prefixData = withUnsafeBytes(of: &prefix) { Data($0) }
        try writeAll(fd, prefixData)
        try writeAll(fd, body)

        // 流式读响应直到 done=true
        while true {
            if isCancelled() { return }
            let lenData = try readExact(fd, 4)
            let n = lenData.withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }.bigEndian
            let payload = try readExact(fd, Int(n))
            let resp = try JSONDecoder().decode(SearchResponse.self, from: payload)
            if !resp.items.isEmpty { onBatch(resp.items) }
            if resp.done { break }
        }
    }

    /// 查询 daemon 状态。连不上 socket 时抛 DaemonError.notRunning。
    public func status() throws -> StatusResponse {
        let fd = try connectSocket()
        defer { close(fd) }

        let body = try JSONEncoder().encode(WireRequest.status)
        var prefix = UInt32(body.count).bigEndian
        let prefixData = withUnsafeBytes(of: &prefix) { Data($0) }
        try writeAll(fd, prefixData)
        try writeAll(fd, body)

        let lenData = try readExact(fd, 4)
        let n = lenData.withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }.bigEndian
        let payload = try readExact(fd, Int(n))
        return try JSONDecoder().decode(StatusResponse.self, from: payload)
    }

    /// 连接 Unix socket，返回已连接的 fd；连接失败抛 DaemonError.notRunning。
    private func connectSocket() throws -> Int32 {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw DaemonError.io }

        var nosigpipe: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &nosigpipe, socklen_t(MemoryLayout<Int32>.size))

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let pathOK: Bool = socketPath.withCString { src in
            withUnsafeMutablePointer(to: &addr.sun_path) { dst in
                dst.withMemoryRebound(to: CChar.self, capacity: 104) { buf -> Bool in
                    if strlen(src) >= 104 { return false }
                    strcpy(buf, src)
                    return true
                }
            }
        }
        guard pathOK else { close(fd); throw DaemonError.io }

        let size = socklen_t(MemoryLayout<sockaddr_un>.size)
        let connected = withUnsafePointer(to: &addr) { p in
            p.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, size) }
        }
        guard connected == 0 else { close(fd); throw DaemonError.notRunning }
        return fd
    }

    private func writeAll(_ fd: Int32, _ data: Data) throws {
        try data.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
            var sent = 0
            let base = raw.baseAddress!
            while sent < data.count {
                let w = write(fd, base + sent, data.count - sent)
                if w > 0 { sent += w; continue }
                if w < 0 && errno == EINTR { continue }
                throw DaemonError.io
            }
        }
    }

    private func readExact(_ fd: Int32, _ count: Int) throws -> Data {
        var buf = Data(count: count)
        try buf.withUnsafeMutableBytes { (raw: UnsafeMutableRawBufferPointer) in
            var got = 0
            let base = raw.baseAddress!
            while got < count {
                let r = read(fd, base + got, count - got)
                if r > 0 { got += r; continue }
                if r == 0 { throw DaemonError.closed }   // EOF：连接提前关闭
                if errno == EINTR { continue }
                throw DaemonError.io
            }
        }
        return buf
    }

    /// 默认 socket 路径，与 daemon config.rs 拼法一致。
    public static func defaultSocketPath() -> String {
        let home = FileManager.default.homeDirectoryForCurrentUser
        return home
            .appendingPathComponent("Library/Application Support/mac-everything/mac-everything.sock")
            .path
    }
}
