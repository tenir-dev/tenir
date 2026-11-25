// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

// The console's one script. Every page works without it. It keeps a second
// click from sending a form again; it opens the ask panel beside the page
// and shows the answer as it comes; and while the page stays open it reads
// the page again every few seconds and puts in place each part that
// changed, announced once, in words, without taking the focus. A part
// that holds the focus waits for the next round. When the keeper does not
// answer, what is on screen stays, and the banner says since when.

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

  // The ask panel: Ask in the header opens it beside the page, or over it
  // on a narrow screen, and closing it returns to where the reader was.
  // The exchange lives here, in the page, and goes with each question.
  const panel = document.getElementById("ask");
  const opener = document.querySelector(".ask-open");
  if (panel && opener) {
    const form = panel.querySelector("form.ask-form");
    const list = panel.querySelector(".exchange");
    const field = form && form.querySelector("textarea");
    const kept = form && form.querySelector("input[name='exchange']");
    const token = form && form.querySelector("input[name='form']");
    let back = null;

    const close = () => {
      panel.hidden = true;
      if (back && document.contains(back)) {
        back.focus();
      }
    };

    opener.addEventListener("click", (event) => {
      event.preventDefault();
      back = document.activeElement;
      panel.hidden = false;
      if (field) {
        field.focus();
      }
    });
    panel.querySelector("[data-ask='close']").addEventListener("click", close);
    panel.addEventListener("keydown", (event) => {
      if (event.key === "Escape") {
        close();
      }
    });

    const paragraph = (text, kind) => {
      const p = document.createElement("p");
      if (kind) {
        p.className = kind;
      }
      p.textContent = text;
      return p;
    };

    // A request the answer carries, as a form to the console's own /act.
    const button = (wanted) => {
      const action = document.createElement("form");
      action.method = "post";
      action.action = "/act";
      action.className = "inline";
      const fields = [["form", token ? token.value : ""], ...wanted.fields];
      for (const [name, value] of fields) {
        const input = document.createElement("input");
        input.type = "hidden";
        input.name = name;
        input.value = value;
        action.append(input);
      }
      const submit = document.createElement("button");
      submit.type = "submit";
      submit.textContent = wanted.label;
      action.append(submit);
      return action;
    };

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      const question = field.value.trim();
      if (!question || form.dataset.asking === "yes") {
        return;
      }
      form.dataset.asking = "yes";
      const turn = document.createElement("li");
      turn.append(paragraph(question, "asked"));
      const thinking = paragraph("Thinking…", "thinking");
      turn.append(thinking);
      list.append(turn);
      const body = new URLSearchParams(new FormData(form));
      field.value = "";
      let said = null;
      try {
        const answer = await fetch(form.action, {
          method: "POST",
          credentials: "same-origin",
          headers: { accept: "application/x-ndjson" },
          body,
        });
        const reader = answer.body.getReader();
        const decoder = new TextDecoder();
        let pending = "";
        for (;;) {
          const { value, done } = await reader.read();
          if (done) {
            break;
          }
          pending += decoder.decode(value, { stream: true });
          let end;
          while ((end = pending.indexOf("\n")) >= 0) {
            const line = pending.slice(0, end).trim();
            pending = pending.slice(end + 1);
            if (!line) {
              continue;
            }
            const one = JSON.parse(line);
            if (one.progress !== undefined) {
              thinking.textContent = `Thinking… ${one.progress}`;
            } else if (one.answer !== undefined) {
              said = one.answer;
            }
          }
        }
      } catch (_) {
        said = { failed: "The model did not answer: the console could not reach it. Ask again." };
      }
      thinking.remove();
      if (!said) {
        said = { failed: "The model did not answer: the answer stopped before it ended. Ask again." };
      }
      if (said.failed) {
        turn.append(paragraph(said.failed));
      } else {
        turn.append(paragraph(said.text, "answer"));
        for (const part of said.parts || []) {
          turn.append(paragraph(part.label, "part"));
          const list = document.createElement("ul");
          list.className = "part-lines";
          for (const line of part.lines) {
            const item = document.createElement("li");
            item.textContent = line;
            list.append(item);
          }
          turn.append(list);
        }
        if (said.from) {
          turn.append(paragraph(said.from, "from"));
        }
        if (said.button) {
          turn.append(button(said.button));
        }
        if (said.why_not) {
          turn.append(paragraph(said.why_not, "why-not"));
        }
        const exchange = JSON.parse(kept.value || "[]");
        exchange.push({ who: "person-1", text: question }, { who: "tenir", text: said.text });
        kept.value = JSON.stringify(exchange);
      }
      form.dataset.asking = "";
    });
  }

  // A page that a form led to has no address of its own to read again: it
  // takes the address of the pull request it follows, which a reload opens.
  const follows = document.querySelector("[data-from]");
  if (follows && follows.dataset.from.startsWith("/changes/")) {
    window.history.replaceState(null, "", follows.dataset.from);
  }

  if (document.body && document.body.dataset.keeper) {
    window.setInterval(refresh, EVERY);
    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) {
        refresh();
      }
    });
  }
})();
