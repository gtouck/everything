import Foundation
import MacEverythingKit

let h = Harness()

runWireChecks(h)
runDaemonClientChecks(h)

h.finish()
