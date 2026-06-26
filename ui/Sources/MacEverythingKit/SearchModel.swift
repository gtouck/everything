import Foundation
import Observation

@MainActor
@Observable
public final class SearchModel {
    public var query: String = "" { didSet { scheduleSearch() } }
    public var isGlob: Bool = false { didSet { scheduleSearch() } }
    public var caseSensitive: Bool = false { didSet { scheduleSearch() } }
    public var results: [FileItem] = []
    public var daemonDown: Bool = false

    // 过滤与排序属性
    public var scope: Scope = .everywhere
    public var kindFilter: Kind = .all
    public var sortOrder: SortOrder = .name

    /// 依次 scope→kind→sort 过滤排序的最终结果
    public var filteredResults: [FileItem] {
        let scoped = results.filter { ScopePrefix.matches($0, scope, home: home) }
        let kinded = scoped.filter { KindClassifier.matches($0, kindFilter) }
        return SortComparator.sorted(kinded, by: sortOrder)
    }

    private let client: any FileQuerying
    private let debounceMs: Int
    private let home: String
    private let limit = 1000
    private var task: Task<Void, Never>?
    private var currentToken: CancellationToken?

    public init(client: any FileQuerying = DaemonClient(socketPath: DaemonClient.defaultSocketPath()),
                debounceMs: Int = 150,
                home: String = FileManager.default.homeDirectoryForCurrentUser.path) {
        self.client = client
        self.debounceMs = debounceMs
        self.home = home
    }

    /// 等待当前在途查询完成（自检与视图均可用）。
    public func awaitCurrentSearch() async {
        await task?.value
    }

    private func scheduleSearch() {
        task?.cancel()
        currentToken?.cancel()          // 取消上一次后台查询，避免旧结果覆盖新结果
        let token = CancellationToken()
        currentToken = token
        let q = query, glob = isGlob, cs = caseSensitive
        let debounce = debounceMs
        task = Task { [weak self] in
            if debounce > 0 {
                try? await Task.sleep(for: .milliseconds(debounce))
            }
            if Task.isCancelled { return }
            await self?.runSearch(q, glob, cs, token)
        }
    }

    private func runSearch(_ q: String, _ glob: Bool, _ cs: Bool, _ token: CancellationToken) async {
        if q.isEmpty {
            results = []
            daemonDown = false
            return
        }
        let req = SearchRequest(query: q,
                                mode: glob ? "Glob" : "Substr",
                                case_sensitive: cs,
                                limit: limit)
        let client = self.client
        // 阻塞式 socket IO 放后台，绝不阻塞主线程
        let outcome: Result<[FileItem], DaemonError> = await Task.detached(priority: .userInitiated) {
            var acc: [FileItem] = []
            do {
                try client.query(req, isCancelled: { token.isCancelled }) { acc.append(contentsOf: $0) }
                return .success(acc)
            } catch let e as DaemonError {
                return .failure(e)
            } catch {
                return .failure(.io)
            }
        }.value

        if token.isCancelled { return }   // 已被更新的查询取代，丢弃结果
        switch outcome {
        case .success(let items):
            results = items
            daemonDown = false
        case .failure(let e):
            results = []
            daemonDown = (e == .notRunning)
        }
    }
}
