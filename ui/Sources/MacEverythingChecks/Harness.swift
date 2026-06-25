import Foundation

@MainActor
final class Harness {
    private(set) var failures = 0
    private var total = 0

    func check(_ cond: Bool, _ msg: String) {
        total += 1
        if cond {
            print("ok   - \(msg)")
        } else {
            print("FAIL - \(msg)")
            failures += 1
        }
    }

    func finish() -> Never {
        print("---")
        if failures > 0 {
            print("\(failures)/\(total) FAILED")
            exit(1)
        }
        print("ALL PASS (\(total) checks)")
        exit(0)
    }
}
