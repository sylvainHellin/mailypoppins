// A reader frame that goes away while the `mpmsg` scheme is still answering
// it makes WebKit stop the request on the main thread. Answered from another
// thread, the stop could land between wry's check of the request and its
// call into it, and WebKit threw there; under `panic = "abort"` that killed
// the app (PERSO-367, tauri-apps/wry#1822). This spec tears frames down at
// every stage of their load and checks the app still answers.
//
// The debug build unwinds, and so does the release build since PERSO-367, so
// wry's catch would save the app even if the race came back. Building with
// `CARGO_PROFILE_DEV_PANIC=abort` is what makes this spec fail on the race:
// answered off the main thread, that build aborted in four runs out of four,
// by round 300 at the latest, at `didReceiveResponse` and `didReceiveData`.

import { $, browser, expect } from "@wdio/globals";
import { open, openMailbox } from "../helpers.ts";

const ROUNDS = 400;

describe("a reader frame stopped mid-answer", () => {
  it("leaves the app running", async () => {
    await openMailbox("Inbox");
    const stopped = await browser.executeAsync((rounds: number, done: (n: number) => void) => {
      const url = "mpmsg://localhost/work/1001";
      let round = 0;
      const next = () => {
        if (round === rounds) return done(round);
        const frame = document.createElement("iframe");
        frame.style.display = "none";
        frame.src = `${url}?round=${round}`;
        document.body.append(frame);
        // From at once to a few milliseconds in: before, during and after
        // the scheme's answer.
        setTimeout(() => {
          frame.remove();
          round += 1;
          next();
        }, round % 7);
      };
      next();
    }, ROUNDS);
    expect(stopped).toBe(ROUNDS);

    await open("Angebot Dachsanierung");
    // The reader mode is a setting the run's specs share, and 02-reader
    // leaves it on Text, where no frame is drawn.
    await $(
      'aside[aria-label="Reader"] [role="group"][aria-label="Reader mode"] button[title^="Show the HTML version"]',
    ).click();
    await expect(
      $('aside[aria-label="Reader"] iframe[data-slot="reader-frame"][title$=": Angebot Dachsanierung"]'),
    ).toBeDisplayed();
  });
});
