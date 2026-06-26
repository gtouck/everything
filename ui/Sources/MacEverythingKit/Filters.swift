import Foundation

public enum Kind: Equatable { case all, documents, images, folders, code, apps }

public enum KindClassifier {
    static let imageExt: Set<String> = ["png","jpg","jpeg","gif","heic","tiff","bmp","webp","svg"]
    static let codeExt:  Set<String> = ["rs","swift","py","js","ts","c","cpp","h","hpp","go","rb","java","sh","toml","json","yaml","yml"]
    static let docExt:   Set<String> = ["pdf","txt","md","doc","docx","pages","rtf","key","ppt","pptx","xls","xlsx","csv"]

    public static func kind(of item: FileItem) -> Kind {
        let name = (item.path as NSString).lastPathComponent
        let ext = (name as NSString).pathExtension.lowercased()
        if item.isDir { return ext == "app" ? .apps : .folders }
        if ext == "app" { return .apps }
        if imageExt.contains(ext) { return .images }
        if codeExt.contains(ext) { return .code }
        if docExt.contains(ext) { return .documents }
        return .documents // 其它归 Documents 兜底
    }
    public static func matches(_ item: FileItem, _ filter: Kind) -> Bool {
        filter == .all || kind(of: item) == filter
    }
}

public enum SortOrder: Equatable { case name, date, size }

public enum SortComparator {
    public static func sorted(_ items: [FileItem], by order: SortOrder) -> [FileItem] {
        switch order {
        case .name: return items.sorted {
            ($0.path as NSString).lastPathComponent.localizedCaseInsensitiveCompare(
                ($1.path as NSString).lastPathComponent) == .orderedAscending }
        case .date: return items.sorted { $0.mtime > $1.mtime }   // 新→旧
        case .size: return items.sorted { $0.size > $1.size }     // 大→小
        }
    }
}

public enum Scope: Equatable { case everywhere, thisMac, iCloud, documents, downloads, desktop }

public enum ScopePrefix {
    public static func prefix(_ scope: Scope, home: String) -> String? {
        switch scope {
        case .everywhere: return nil
        case .thisMac:    return "/"
        case .iCloud:     return home + "/Library/Mobile Documents"
        case .documents:  return home + "/Documents"
        case .downloads:  return home + "/Downloads"
        case .desktop:    return home + "/Desktop"
        }
    }
    public static func matches(_ item: FileItem, _ scope: Scope, home: String) -> Bool {
        guard let p = prefix(scope, home: home) else { return true }
        // 与 daemon 一致按 NFC 比较；路径已是 NFC，直接前缀比对。
        return item.path == p || item.path.hasPrefix(p.hasSuffix("/") ? p : p + "/")
    }
}
