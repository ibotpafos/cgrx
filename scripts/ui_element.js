// Pass to a browser locator's evaluate(). Return identifiers only, never props or text.
module.exports = (element) => {
  const valid = value => typeof value === "string" && /^[A-Z][A-Za-z0-9_$]{1,95}$/.test(value);
  let marker;
  for (let node = element, i = 0; node && i < 12; i++, node = node.parentElement) {
    const hint = node.getAttribute("data-cgrx-component");
    if (valid(hint)) return {origin: "dom", component: hint};
    const token = node.getAttribute("data-testid") || node.getAttribute("data-slot");
    if (!marker && /^[a-z][a-z-]{2,62}$/.test(token || "")) marker = token;
    const key = Object.keys(node).find(k => k.startsWith("__reactFiber$"));
    if (!key) continue;
    // React internals are optional and version dependent. Skip host nodes.
    let fiber = node[key];
    for (let j = 0; fiber && j < 48; j++, fiber = fiber.return) {
      const t = fiber.type;
      if (!t || typeof t === "string") continue;
      const name = t.displayName || t.name || t.render?.displayName || t.render?.name || t.type?.name;
      if (valid(name)) return {origin: "react", component: name};
    }
  }
  return marker ? {origin: "dom", marker} : {origin: "dom"};
}
