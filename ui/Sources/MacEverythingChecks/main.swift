import Foundation
import MacEverythingKit

let h = Harness()

runWireChecks(h)
runDaemonClientChecks(h)
runFiltersChecks(h)
await runSearchModelChecks(h)
await runStatusModelChecks(h)

h.finish()
