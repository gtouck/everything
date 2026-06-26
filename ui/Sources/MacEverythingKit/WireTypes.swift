import Foundation

/// 查询请求。字段名 / mode 取值必须与 Rust `ipc::Request` 逐字一致。
public struct SearchRequest: Encodable, Sendable {
    public let query: String
    public let mode: String          // "Substr" | "Glob"
    public let case_sensitive: Bool
    public let limit: Int

    public init(query: String, mode: String, case_sensitive: Bool, limit: Int) {
        self.query = query
        self.mode = mode
        self.case_sensitive = case_sensitive
        self.limit = limit
    }
}

/// 一条命中。JSON key `is_dir` 映射到 isDir。
public struct FileItem: Decodable, Sendable, Identifiable, Hashable {
    public let path: String
    public let size: UInt64
    public let mtime: Int64
    public let isDir: Bool
    public var id: String { path }

    enum CodingKeys: String, CodingKey {
        case path, size, mtime
        case isDir = "is_dir"
    }

    public init(path: String, size: UInt64, mtime: Int64, isDir: Bool) {
        self.path = path
        self.size = size
        self.mtime = mtime
        self.isDir = isDir
    }
}

/// 一批响应。读到 done == true 为止。
public struct SearchResponse: Decodable, Sendable {
    public let items: [FileItem]
    public let done: Bool
}

public enum DaemonError: Error, Equatable, Sendable {
    case notRunning   // connect 失败：daemon 未运行
    case io           // 其它 socket IO 错误
    case closed       // 读流中途 EOF
}

/// 与 Rust `ipc::Request` 外部标签编码对齐。
/// - `.search(r)` 编码为 `{"Search":{...SearchRequest 字段...}}`
/// - `.status`    编码为字符串 `"Status"`（单元变体，Rust serde 默认）
public enum WireRequest: Encodable {
    case search(SearchRequest)
    case status

    public func encode(to encoder: Encoder) throws {
        switch self {
        case .search(let r):
            var c = encoder.container(keyedBy: DynamicKey.self)
            try c.encode(r, forKey: DynamicKey("Search"))
        case .status:
            var s = encoder.singleValueContainer()
            try s.encode("Status")
        }
    }

    struct DynamicKey: CodingKey {
        var stringValue: String
        init(_ s: String) { stringValue = s }
        init?(stringValue: String) { self.stringValue = stringValue }
        var intValue: Int? { nil }
        init?(intValue: Int) { nil }
    }
}

/// Rust daemon 状态响应。JSON key 为 snake_case，映射到 camelCase 属性。
public struct StatusResponse: Decodable, Sendable {
    public let itemCount: UInt64
    public let lastEventId: UInt64
    public let lastModified: Int64

    public init(itemCount: UInt64, lastEventId: UInt64, lastModified: Int64) {
        self.itemCount = itemCount
        self.lastEventId = lastEventId
        self.lastModified = lastModified
    }

    enum CodingKeys: String, CodingKey {
        case itemCount = "item_count"
        case lastEventId = "last_event_id"
        case lastModified = "last_modified"
    }
}

/// 查询能力抽象。DaemonClient 是生产实现；自检用 stub。
public protocol FileQuerying: Sendable {
    /// 阻塞式查询；每读到一批结果回调 onBatch；isCancelled 为 true 时尽快中止。
    func query(_ req: SearchRequest,
               isCancelled: () -> Bool,
               onBatch: ([FileItem]) -> Void) throws

    /// 查询 daemon 状态（索引条目数、最后事件、最后修改时间戳）。连接失败抛 DaemonError.notRunning。
    func status() throws -> StatusResponse
}

/// 跨线程取消信号。Task 取消不会自动停止后台阻塞 IO，故用显式令牌轮询。
public final class CancellationToken: @unchecked Sendable {
    private let lock = NSLock()
    private var cancelled = false

    public init() {}

    public func cancel() {
        lock.lock(); cancelled = true; lock.unlock()
    }

    public var isCancelled: Bool {
        lock.lock(); defer { lock.unlock() }
        return cancelled
    }
}
