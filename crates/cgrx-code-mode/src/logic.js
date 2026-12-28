const logicApp = obj.desktop.app("com.apple.logic10");
obj.logic = Object.freeze({
  windows: async () => (await logicApp.run([["windows"]])).windows,
  close: () => logicApp.run([["logic", '{"steps":[["close"]]}']]),
  bind(id, title) {
    if (!Number.isSafeInteger(id) || id <= 0 || id > 4294967295 ||
        typeof title !== "string" || !title.trim() || title.length > 512)
      throw new TypeError("Expected Logic window ID and exact title");
    const call = (action, value) =>
      logicApp.run([["logic", JSON.stringify({id, title, action, value})]]);
    const panel = name => Object.freeze({
      open: () => call("show", name),
      close: () => call("hide", name)
    });
    return Object.freeze({
      status: () => call("status"),
      run: plan => call("run", plan),
      mixer: panel("Mixer"),
      inspector: panel("Inspector"),
      track: Object.freeze({
        select: name => call("select", name),
        volume: db => call("volume", db)
      }),
      plugin: Object.freeze({open: name => call("plugin", name)}),
      analyze: () => call("analyze")
    });
  }
});
