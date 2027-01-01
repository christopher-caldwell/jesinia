# Running a native review

From the intended checkout, confirm the branch, HEAD, local edits and signed build. Use the project build and launcher. Never assume the default worktree or a window with the same name is the build you just made.

## Create a fresh text-only library

After `scripts/build-app`, run the helper below with a new short trial name. It explicitly creates and migrates a new disposable library, imports the project's generated text and writes a private receipt stub. It refuses reuse. It neither opens a window nor installs models.

```sh
python3 .agents/skills/jesinia-ui-review/scripts/start-review.py layout-trial --segments 720
scripts/run-desktop "$PWD/.local/ui-review/layout-trial/library"
```

Use this for list density, text wrapping, search and navigation. For an empty library use the helper's `--empty` option with a different name. For audio or identity work use the [speaker fixture guidance](speaker-loop.md). Missing audio or an unavailable model can be a useful negative case only.

## Operate and observe

- Verify the disposable title before interacting. An AppKit launch can leave the old process open while a new one starts. Quit only your own test session. Recheck after resizing because narrow navigation can hide the library list. Re-read accessibility elements after each transition. Check actual pixels for clipped, occluded or inactive controls.
- Use the visible buttons and keyboard in the signed app. For an intermediate state too brief to inspect reliably, reproduce it with a held fake in the GPUI harness. Identify which path used a fake.
- Compare the same content at narrow and wide sizes. Test adverse states that the change can affect. A sparse wide column and clipped narrow buttons are both defects. After a fix build again, repeat the original actions and inspect adjacent screens.
- Use one receipt per trial. Record build identity and any dirty files, synthetic data and model, actual size and sidebar, steps, clicks, waits, observed state, saved outcome, repair and retest. Mark missing evidence explicitly. For each defect distinguish an initial failure from the result on the final build.
- Keep receipts and any images private under ignored `.local/ui-review/`. Keep synthetic evidence needed for follow-up. Close the app before retiring disposable copies. Never clean by a broad worktree or temporary-directory glob.
