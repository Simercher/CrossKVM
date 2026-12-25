# CrossKVM

## Verification

- Match the amount of verification to the size of the change. Run the existing tests plus a few targeted checks by default.
- Ask before starting long mutation or deliberate-breakage test suites, and state how many cases you plan to run and what they would prove.
- If a background verification agent runs long, report what is already confirmed and offer to stop it instead of advising to wait.

## Testing

### Manual and hardware testing steps

- Before telling me to click a menu item or change a setting, confirm in the code or config that it exists in the installed build, and quote its exact label.
- State which machine (Mac or Windows) and which display each step applies to, and what result to expect.
- Mention any side effects a setting has on edge switching, Edge Lock or Game Mode.
- Never refer to a script or file as available until it has been written; give its full path once it exists.

## Workflow

### Before editing or designing

- When a project has more than one copy (e.g. a workspace and a backup folder), confirm the target directory before making changes.
- Preserve existing line endings when editing files by script.
- In design or grilling sessions, ask one question at a time and wait for my answer. You may include a recommendation, but it is not decided until I reply.
- Restate behavior rules in one sentence (who controls, which direction, what triggers it) before implementing them.
