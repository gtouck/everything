import Foundation
import MacEverythingKit

let h = Harness()

runWireChecks(h)
runDaemonClientChecks(h)
await runSearchModelChecks(h)

h.finish()
