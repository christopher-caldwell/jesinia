# Investigating an unexpected measurement

## Check the comparison first

Use Darwin physical footprint for the primary memory series. Record RSS separately. Sample the same process identity at each interval. When using raw libproc CPU ticks, apply the Mach timebase once before dividing deltas by monotonic elapsed time. Some tools already report nanoseconds. Count child processes consistently and never add a model worker to only one side of an idle comparison.

A debug test binary in a large Cargo directory can yield a misleading baseline. In Parakeet, the same binary and fixture used about 119 MB there and 22 MB in a small directory. CoreText font registration enumerated neighboring entries. Verify identical executable bytes and change only the location to test this. Neither result represents a rendered release.

## Separate peak from retention

Keep the window and selection constant at every checkpoint. Try switching screens without opening large content, then opening a long document and returning to the same short one. Reverse the order in a fresh process. For endurance, verify the document ID or distinct expected row count after every switch. Sample after the first return and periodically after warmup, with equal settle times.

For the isolated app PID, use `vmmap -summary "$pid"` at matched checkpoints. Compare allocated bytes and counts, dirty and swapped pages, empty allocator regions and IOSurface. These categories overlap. A rise in dirty pages without proportional live growth suggests allocator reuse or fragmentation. It cannot identify all retained objects. Continued live growth after warmup merits a separate allocation trace. Keep intrusive diagnostics out of the clean timing run.

Parakeet's reader needs decoded evidence, corrected text and a lowercase Find index while open. Check for serialized rows held alongside decoded data, repeated copies and temporary sorting of large payloads. Inspect the actual SQLite plan on a disposable fixture. Preserve timed and untimed order, tie breaks, corrections and search behavior. A lower peak with overlapping final footprints is a peak improvement only.

## Locate slow frames

Correlate late frames with the active screen and phase. Inspect layout request, prepaint, paint and submission separately. Sample the isolated process during the expensive action with `sample "$pid" 5 1 -file "$trial/stacks.txt"`. In GPUI, repeated flex measurement can appear in prepaint. When the pane width is already known, compare explicit sizing with intrinsic measurement. For long lists, test visible rows plus overscan and verify scrolling, focus and narrow windows.

Report p95 and the number of timed frames. Check whether the input reached the intended control and content actually changed. Keep database completion, UI submission and physical display latency distinct. A hidden window or sleeping display can record successful switches with zero presented frames.
