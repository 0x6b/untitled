# Build GhostText for untitled

The same patched build works in Chrome and Firefox. You need Git, Node.js 24 or later, and npm. The generated manifest requires Chrome 120 or later or Firefox 140 or later on desktop. Run the commands below in a shell from the root of your untitled checkout (for example, Git Bash on Windows). They clone GhostText alongside untitled.

Look for **GhostText for Untitled** and the Untitled app icon in your browser's extensions list. The patch includes PNGs rendered from [Untitled's app icon](../../assets/icon/untitled.svg), so building the extension does not require an image converter.

## Clone, patch, and build

```sh
patch="$PWD/docs/ghosttext/ghosttext-selection.patch"
cd ..
git clone https://github.com/GhostText/GhostText.git
cd GhostText
git checkout --detach 7a54c5ff585dc8ca419e1ff48393bdc8e6217f48
git apply --check "$patch"
git apply "$patch"
npm ci --ignore-scripts
npm run build
```

Load the generated `distribution/` directory, not `source/`. There is no browser-specific build flag. The [patch](ghosttext-selection.patch) removes the Safari-only manifest rewrite from the npm scripts, adds selection-only sync in native text fields, lets you return to an existing editor tab by invoking GhostText again, and enables **Browser ↗** to return to the original field. It also adds <kbd>Ctrl</kbd>+<kbd>Enter</kbd> form submission, marks connected fields with a subtle gradient line along the bottom edge, and removes the background log that printed the full message.

Build in a disposable environment without credentials if possible. `npm ci --ignore-scripts` uses the upstream lockfile and skips install scripts, but the build itself runs dependency code. Review `npm audit` and the generated `distribution/manifest.json` before loading the extension.

The patched extension sends the full page URL on connection only when the editor advertises support for it. The tab label shows just the hostname. Untitled saves the full URL, including the query string and fragment, alongside the draft in its unencrypted local session database (`session-v3.sqlite`).

## Chrome: load unpacked

1. Open `chrome://extensions` and enable **Developer mode**.
2. Click **Load unpacked** and choose `GhostText/distribution/`.
3. After rebuilding, click **Reload** on GhostText's card, then reload the page you want to edit. The unpacked copy is not updated by the Chrome Web Store.

## Firefox: load a temporary add-on

1. Open `about:debugging#/runtime/this-firefox` (**This Firefox**).
2. Click **Load Temporary Add-on…** and select `GhostText/distribution/manifest.json`.
3. After rebuilding, click **Reload** on GhostText's card, then reload the page you want to edit. Firefox removes the temporary add-on when it restarts; load the same manifest again or use the signed installation below.

## Firefox: keep it installed with unlisted signing

Standard Firefox requires a [Mozilla-signed add-on](https://extensionworkshop.com/documentation/publish/signing-and-distribution-overview/) for permanent installation. **Unlisted** means there is no public Firefox Add-ons listing; you still submit the build and its source to Mozilla for validation and review.

1. The patch sets `browser_specific_settings.gecko.id` to `ghosttext-for-untitled@0x6b.github.io` for Untitled releases. If you sign an independent fork, choose your own unique ID in `source/manifest.json` before the first submission. Keep it for updates. Leave `gecko.update_url` unset for manual updates.
2. Review the patch's [Firefox data permissions](https://extensionworkshop.com/documentation/develop/firefox-builtin-data-consent/). Firefox provides built-in consent from version 140 on desktop and 142 on Android. GhostText sends the connected field's contents, page title, host, supported page URL and selection positions to a separate local process. The declaration covers personal identifiers, health, payment and authentication information, and private messages that users may type or paste into the field. GhostText does not inspect the text to filter out those categories or target password inputs.
3. From the patched GhostText checkout, run `npm run build` again. ZIP the **contents** of `distribution/` so `manifest.json` is at the root of the archive. For example, with Python 3:

   ```sh
   (cd distribution && python3 -m zipfile -c ../ghosttext-firefox.zip *)
   ```

   Prepare a separate [source ZIP](https://extensionworkshop.com/documentation/publish/source-code-submission/) for the minified build: include the patched GhostText source with your manifest changes, build configuration, `package-lock.json`, and instructions with the OS, Node.js and npm versions used and the exact build commands. Exclude `.git/`, `node_modules/`, `distribution/`, caches, and credentials.
4. Sign in to the [Firefox Add-ons Developer Hub](https://addons.mozilla.org/developers/addon/submit/). Choose **On your own**, not **On this site**. Upload `ghosttext-firefox.zip` and supply the source ZIP when prompted. In the review notes, explain the loopback connection and how to test it with `guntitled`. Address any validation or review issues before downloading the signed `.xpi` from **My Submissions**. See [Mozilla's self-distribution walkthrough](https://extensionworkshop.com/documentation/publish/submitting-an-add-on/#self-distribution).
5. Remove any temporary copy and open **Add-ons and themes** (`about:addons`). From the gear menu, choose **Install Add-on From File…** and select the signed `.xpi`. To update, reuse the same add-on ID, bump the version, submit it under the existing unlisted add-on, and install the new signed `.xpi`. Do not edit the `.xpi` after signing.

## Check the connection

Disable the store copy or use a separate browser profile to avoid mixing the two versions. Start `guntitled`, focus a non-sensitive `textarea`, and click the GhostText toolbar icon. A dedicated GhostText tab should open in Untitled. Try editing in both directions, moving the selection without typing, and clicking **Browser ↗** to return to the field.

Connected tabs show the site favicon when the extension can read it, or `👻` otherwise. For example, the extension skips favicons hosted on another origin. A disconnected tab shows a slashed ghost. Untitled does not fetch favicons or save them to the session database.

In a connected tab, **<kbd>Ctrl</kbd>+<kbd>Enter</kbd> sends the current editor text and requests submission** without deliberately switching to the browser. By default it submits the associated HTML form with normal browser validation and does not guess between multiple submit buttons.

For a field outside a form (including `contenteditable`), or to choose a particular button, use **Browser ↗** to focus the connected field, press **<kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>S</kbd>**, then click the page's enabled send button within 15 seconds. GhostText intercepts the click to bind the button without activating it. Press <kbd>Esc</kbd> to cancel the picker. Back in Untitled, <kbd>Ctrl</kbd>+<kbd>Enter</kbd> syncs your text before clicking the chosen button.

If GhostText can identify the form or local container, the field, and the button by unique attributes, it offers to remember the choice on this device. The default path applies only to this URL. For pages such as `/code/session_123`, enter `/code/session_*` once to reuse the choice on other matching URLs without another prompt. The wildcard cannot cross `/`; the origin, query, and fragment must still match exactly. Cancel the prompt to keep the new choice for this connection only without changing anything already saved. GhostText saves the URL scope and element identifiers in extension storage, not the field contents. It does not save rules from private windows or embedded frames.

If the form has no unique identifier, GhostText can remember the field and button by their `data-testid` values. Each value must be unique within that form. Other forms on the page can reuse the same values. For example, a `/threads/*` rule can work across threads even if the field's `id` changes. GhostText only looks for the button in the connected field's own form.

If a nearby container has no usable identifier and neither element belongs to a form, GhostText can instead remember a pair of `data-testid` identifiers. Both elements must be unique in the page and share a nearby container below the page's main region, if it has one. GhostText checks their relative structure again before sending, and refuses to click if either identifier becomes ambiguous or the structure changes.

To overwrite a saved choice, pick a button again and enter the same path or pattern. An exact path can override a pattern for one page. Enter `forget` to remove this field's saved rules that match the current URL, including any matching pattern. The newly picked button remains available until disconnect.

When reusing a saved choice, GhostText clicks only a unique, visible, enabled match within the identified form or local container of the connected field. If the saved choice is unavailable, GhostText does not try another button or fall back to native form submission. Use <kbd>Alt</kbd>+<kbd>Shift</kbd>+<kbd>S</kbd> to pick again. A connection-only choice can still recover a replaced button by matching its identity and form owner within the original container. No new extension permissions are required.

If you save `/chat/*`, the same connection can follow `/chat/new` → `/chat/123` → `/chat/456` without prompting. Both URLs must match the same saved wildcard rule, and GhostText must still identify the connected field and its button uniquely. The editor uses the updated URL for reconnects.

**This also applies when you switch conversations yourself.** Check the current conversation before sending. Use an exact path to restrict the connection to one conversation. Native forms and buttons picked for one connection only also require the original URL.

**Sync paused** means the connection is still open, but GhostText cannot verify the current field or URL. It skips updates in both directions and never queues a submission. When the original field returns or the saved rule matches again, the next edit or <kbd>Ctrl</kbd>+<kbd>Enter</kbd> works on the same connection. To switch to a different field or a URL outside the rule, focus the field and invoke GhostText again.

This cannot submit through keyboard-only controls or sites that require a trusted click. It does not send uncommitted IME text. Use **Browser ↗** to finish manually when needed. The status reports a submission request, not confirmation that the site accepted it.

Keep the extension's server port at the default `4001`; no Native Messaging host or untitled configuration file is needed. GhostText sends the field contents to the loopback listener, but the protocol does not authenticate either peer. A different local process that owns that port could receive text and, with this patch, request form submission. Verify that `guntitled` is listening before connecting, use a trusted extension, and do not grant broader site permissions unless needed.

Untitled saves the text and a random connection ID in its local session database. If the connection drops unexpectedly, the patched extension retries up to five times, waiting 0.5, 1, 2, 4, and 8 seconds before successive attempts. A successful reconnection resets the retry count. Untitled resumes the existing tab, even after an editor restart, only if the ID, page URL, and draft text match.

After a disconnect, the tab shows **Reconnecting…** in place of **Browser ↗** for up to 32 seconds. The status bar shows which attempt succeeded or found differing text. When the text differs, both copies stay untouched. Reloading the browser page or explicitly stopping GhostText ends the retry session. Avoid opening sensitive fields if you do not want their contents saved locally.

When updating, choose and review an explicit upstream commit, check that the patch still applies, rebuild from its lockfile, and reload the local extension.

Untitled distributes the patch only. The upstream GhostText material in the patch retains the [GhostText MIT license](LICENSE-GhostText). Untitled's additions, including the icons rendered from its app icon, are [GPL-3.0-or-later](../../LICENSE).
