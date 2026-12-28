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

// Back may show the page as it was left.
window.addEventListener("pageshow", () => {
  document.querySelectorAll("form[data-sent]").forEach((form) => {
    delete form.dataset.sent;
    buttons(form).forEach((button) => (button.disabled = false));
  });
});

// Copies a new key. Without this it is selected and copied by hand.
const copy = document.getElementById("copy");
const field = document.getElementById("key");
const said = document.getElementById("copied");

if (copy && field && said && navigator.clipboard) {
  copy.hidden = false;
  copy.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(field.value);
      said.textContent = "Copied";
    } catch {
      field.select();
      said.textContent = "Not copied. Select the key and copy it.";
    }
  });
}
