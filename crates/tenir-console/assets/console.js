// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

// The console's one script. Every page works without it. It does two
// things: it keeps a second click from sending a form again, and while the
// page stays open it reads the page again every few seconds and puts in
// place each part that changed, announced once, in words, without taking
// the focus. A part that holds the focus waits for the next round. When the
// keeper does not answer, what is on screen stays, and the banner says
// since when.

"use strict";

(() => {
  const EVERY = 10000;

  document.addEventListener("submit", (event) => {
    const form = event.target;
    if (!(form instanceof HTMLFormElement) || form.method.toLowerCase() !== "post") {
      return;
    }
    if (form.dataset.sent === "yes") {
      event.preventDefault();
      return;
    }
    form.dataset.sent = "yes";
    for (const button of form.querySelectorAll("button")) {
      button.setAttribute("aria-disabled", "true");
    }
  });

  const announce = (words) => {
    const region = document.getElementById("announce");
    if (!region) {
      return;
    }
    region.textContent = "";
    window.setTimeout(() => {
      region.textContent = words;
    }, 50);
  };

  const parts = (doc) => {
    const found = new Map();
    for (const element of doc.querySelectorAll("[data-part]")) {
      found.set(element.dataset.part, element);
    }
    return found;
  };

  // The words a part goes by: its heading, or its label.
  const named = (element) => {
    const heading = element.querySelector("h1, h2, h3");
    if (heading && heading.textContent.trim()) {
      return heading.textContent.trim();
    }
    return element.getAttribute("aria-label") || "";
  };

  const PLAIN = new Set(["looked", "banner", "decisions-count"]);
  let stopped = false;

  const refresh = async () => {
    if (stopped || document.hidden) {
      return;
    }
    let fetched;
    try {
      const answer = await fetch(window.location.href, {
        credentials: "same-origin",
        cache: "no-store",
        redirect: "manual",
      });
      if (answer.type === "opaqueredirect" || answer.status === 303) {
        stopped = true;
        announce("Your session ended. Sign in again to see what changed.");
        return;
      }
      const kind = answer.headers.get("content-type") || "";
      if (!kind.startsWith("text/html")) {
        return;
      }
      fetched = new DOMParser().parseFromString(await answer.text(), "text/html");
    } catch (_) {
      return;
    }
    const silent = fetched.body.dataset.keeper === "silent";
    const here = parts(document);
    const there = parts(fetched);
    const changed = [];
    for (const [name, element] of here) {
      const fresh = there.get(name);
      if (!fresh) {
        continue;
      }
      // What the page read before stays while the keeper is silent.
      if (silent && !PLAIN.has(name)) {
        continue;
      }
      if (element.contains(document.activeElement)) {
        continue;
      }
      if (element.innerHTML === fresh.innerHTML) {
        continue;
      }
      element.replaceChildren(...Array.from(fresh.childNodes, (node) => document.importNode(node, true)));
      if (!PLAIN.has(name)) {
        changed.push(named(element) || "the page");
      }
    }
    if (silent) {
      for (const banner of document.querySelectorAll("[data-part='banner'] [data-stale]")) {
        banner.textContent = banner.dataset.stale;
      }
    }
    const main = document.getElementById("main");
    const shown = main && main.querySelector("[data-part]");
    const freshMain = fetched.getElementById("main");
    if (!silent && main && freshMain && !shown && freshMain.querySelector("[data-part]")) {
      if (!main.contains(document.activeElement)) {
        main.replaceChildren(...Array.from(freshMain.childNodes, (node) => document.importNode(node, true)));
        changed.push("the page, now that the keeper answers again");
      }
    }
    document.body.dataset.keeper = fetched.body.dataset.keeper || document.body.dataset.keeper;
    if (changed.length > 0) {
      announce(`Updated: ${changed.join(", ")}.`);
    }
  };

  if (document.body && document.body.dataset.keeper) {
    window.setInterval(refresh, EVERY);
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) {
        refresh();
      }
    });
  }
})();
