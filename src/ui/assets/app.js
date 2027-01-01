// A form is sent once. The reply to a second send would be shown in place of
// the first, and a new key in the first would be lost.
const buttons = (form) => form.querySelectorAll("button[type=submit]");

document.addEventListener("submit", (event) => {
  const form = event.target;
  if (form.dataset.sent) {
    event.preventDefault();
    return;
  }
  form.dataset.sent = "yes";
  // Later, so that the send that has started keeps its button.
  setTimeout(() => buttons(form).forEach((button) => (button.disabled = true)));
});

const release = () => {
  document.querySelectorAll("form[data-sent]").forEach((form) => {
    delete form.dataset.sent;
    buttons(form).forEach((button) => (button.disabled = false));
  });
};

// Back may show the page as it was left.
window.addEventListener("pageshow", release);

// Copies a new key. Without this it is selected and copied by hand.
const copy = document.getElementById("copy");
const field = document.getElementById("key");
const said = document.getElementById("copied");
const stored = document.getElementById("stored");

// torii cannot show a key again, so leaving its page asks first until the key
// was copied or is said to be stored.
if (field && stored) {
  const ask = (event) => {
    event.preventDefault();
    // Runs only for who stays: Sign out was marked as sent before the question.
    setTimeout(release, 100);
  };
  const rest = () => window.removeEventListener("beforeunload", ask);
  window.addEventListener("beforeunload", ask);
  stored.addEventListener("click", rest);
  field.addEventListener("copy", rest);
  document.addEventListener("copied", rest);
}

if (copy && field && said && navigator.clipboard) {
  copy.hidden = false;
  copy.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(field.value);
      said.textContent = "Copied";
      document.dispatchEvent(new Event("copied"));
    } catch {
      field.select();
      said.textContent = "Not copied. Select the key and copy it.";
    }
  });
}

// Copies a command. Its button stays hidden where copying cannot work.
if (navigator.clipboard) {
  document.querySelectorAll("[data-copy]").forEach((button) => {
    button.hidden = false;
    button.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(button.dataset.copy);
        button.textContent = "Copied";
      } catch {
        button.textContent = "Not copied";
      }
      // The button has a name of its own, so its text is not read out. Emptied
      // first, as the same words again would not be either.
      const said = button.nextElementSibling;
      said.textContent = "";
      setTimeout(() => (said.textContent = button.textContent), 100);
    });
  });
}

// The pages say times in UTC, as limits count. This adds the reader's own.
const now = new Date();
if (now.getTimezoneOffset() !== 0) {
  document.querySelectorAll("[data-utc]").forEach((element) => {
    const at = new Date(element.dataset.utc);
    if (Number.isNaN(at.getTime())) return;
    const clock = { hour: "2-digit", minute: "2-digit", hourCycle: "h23" };
    const day = { weekday: "short", day: "numeric", month: "short" };
    const today = at.toDateString() === now.toDateString();
    const own = document.createElement("span");
    own.className = "own-time";
    own.textContent = ` (${at.toLocaleString("en-GB", today ? clock : { ...day, ...clock })} your time)`;
    element.append(own);
  });
}

// Escape closes the menu of a narrow screen.
const menu = document.querySelector(".menu");
if (menu) {
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || !menu.open) return;
    menu.open = false;
    menu.querySelector("summary").focus();
  });
}

// The figures of a chart's bars, by arrow keys or a tap as by a pointer.
document.querySelectorAll(".plot").forEach((plot) => {
  const columns = [...plot.querySelectorAll(".column")];
  const show = (at) => columns.forEach((column, i) => column.classList.toggle("on", i === at));
  plot.addEventListener("keydown", (event) => {
    const way = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
    if (event.key === "Escape") show(-1);
    // With another key it is the browser's, such as for going back.
    if (!way || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    event.preventDefault();
    const on = columns.findIndex((column) => column.classList.contains("on"));
    const next = on < 0 ? columns.length - 1 : on + way;
    show(Math.min(columns.length - 1, Math.max(0, next)));
  });
  plot.addEventListener("click", (event) => show(columns.indexOf(event.target.closest(".column"))));
  plot.addEventListener("blur", () => show(-1));
});
