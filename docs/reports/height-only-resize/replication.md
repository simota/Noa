# Confirmation experiment (specified before the second measurement)

The first fixed 31-sample run passed the primary goal (median ratio 792.02,
minimum-before / maximum-after 159.32), but the shared-snapshot control had one
85.404 ms final sample versus a 0.152 ms median. This sample is retained; it is
not evidence of 100× latency improvement for every workload.

Run one additional complete 31-sample matrix on both baseline and final code,
with exactly the same input, initialization, warm-ups, timing region and limits.
Add a Linux thread CPU-clock reading **outside** the timed region solely to
distinguish computation from waiting/descheduling in these new samples. Wall
time remains the only speed acceptance metric; CPU values are never used to
discard or adjust a wall sample. The updated harness is copied byte-for-byte
into the baseline checkout, and its hash is recorded for both new runs.

Keep the original benchmark outputs and the two additional outputs separately.
For the primary workload require the original comparison, the repeated
comparison, and also

`minimum(all 62 baseline wall times) / maximum(all 62 final wall times) >= 100`.

This strengthens the original 31-sample condition; it does not replace the
baseline with whichever run is faster or select favorable final samples.
If the combined condition fails, report it as a failed confirmation and resolve
the uncertainty before claiming completion. All controls and their outliers
remain in the report regardless of the result.

The only intervening production edit was removal of an unconfirmed speculative
comment; the resize/storage implementation and data generator are unchanged.
The benchmark was also formatted after its initial capture. Neither change
alters the job or the acceptance condition. The supplemental clock is the only
new instrumentation and is used identically for the second baseline/final pair.
