import Foundation
import MacEverythingKit

private func fi(_ p: String, size: UInt64 = 0, mtime: Int64 = 0, dir: Bool = false) -> FileItem {
    FileItem(path: p, size: size, mtime: mtime, isDir: dir)
}

@MainActor
func runFiltersChecks(_ h: Harness) {
    checkKindClassifier(h)
    checkSortComparator(h)
    checkScopePrefix(h)
}

@MainActor
func checkKindClassifier(_ h: Harness) {
    h.check(KindClassifier.kind(of: fi("/a/x.png")) == .images, "png→images")
    h.check(KindClassifier.kind(of: fi("/a/x.rs")) == .code, "rs→code")
    h.check(KindClassifier.kind(of: fi("/a/App.app", dir: true)) == .apps, "app bundle")
    h.check(KindClassifier.kind(of: fi("/a/dir", dir: true)) == .folders, "dir→folders")
    h.check(KindClassifier.kind(of: fi("/a/x.pdf")) == .documents, "pdf→documents")
    h.check(KindClassifier.matches(fi("/a/x.png"), .all), "all matches everything")
}

@MainActor
func checkSortComparator(_ h: Harness) {
    let items = [fi("/b", size: 1, mtime: 30), fi("/a", size: 3, mtime: 10), fi("/c", size: 2, mtime: 20)]
    h.check(SortComparator.sorted(items, by: .name).map(\.path) == ["/a","/b","/c"], "by name")
    h.check(SortComparator.sorted(items, by: .size).map(\.size) == [3,2,1], "by size desc")
    h.check(SortComparator.sorted(items, by: .date).map(\.mtime) == [30,20,10], "by date desc")
}

@MainActor
func checkScopePrefix(_ h: Harness) {
    let home = "/Users/me"
    h.check(ScopePrefix.matches(fi("/Users/me/Documents/a.txt"), .documents, home: home), "documents prefix")
    h.check(!ScopePrefix.matches(fi("/Users/me/Downloads/a.txt"), .documents, home: home), "not documents")
    h.check(ScopePrefix.matches(fi("/anything"), .everywhere, home: home), "everywhere always")
}
