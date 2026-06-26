import AppKit

/// 针对单条命中的文件系统动作。放在 Kit 因为用 AppKit 做 open/reveal/copy。
/// 全部入参为 `FileItem`，内部转成 file URL 后委托 NSWorkspace / NSPasteboard。
public enum FileActions {
    /// 用默认应用打开文件（目录则在 Finder 中打开）。
    public static func open(_ item: FileItem) {
        NSWorkspace.shared.open(URL(fileURLWithPath: item.path))
    }

    /// 在 Finder 中定位并选中该文件。
    public static func reveal(_ item: FileItem) {
        NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: item.path)])
    }

    /// 把文件**路径字符串**拷到剪贴板。
    public static func copyPath(_ item: FileItem) {
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(item.path, forType: .string)
    }

    /// 把**文件本身**（file URL）拷到剪贴板，可在 Finder 里粘贴出文件。
    public static func copyFile(_ item: FileItem) {
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.writeObjects([URL(fileURLWithPath: item.path) as NSURL])
    }
}
