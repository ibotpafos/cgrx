const desktopApp = target => {
  const address = typeof target === "string" ? {app: target} : {pid: target};
  const run = (steps, options = {}) => obj.computer({...options, ...address, steps});
  return Object.freeze({
    run,
    close: () => run([["close"]]),
    async adjust(windowTitle, values) {
      const entries = Object.entries(values ?? {});
      if (typeof windowTitle !== "string" || !windowTitle.trim() || Array.isArray(values) ||
          !entries.length || entries.length > 8 ||
          entries.some(([name, value]) => !name.trim() || !Number.isFinite(value)))
        throw new TypeError("Expected an exact window title and 1-8 numeric parameters");
      const windows = (await run([["windows"]])).windows.filter(w => w.title === windowTitle);
      if (windows.length !== 1) throw new Error("Expected one matching window");
      const w = desktopApp(target).window(windows[0].id);
      const [result] = await w.batch([{op:"setParameter", windowTitle, values:Object.fromEntries(entries)}]);
      return {...result, windowId:windows[0].id};
    },
    window(id) {
      if (!Number.isSafeInteger(id) || id <= 0 || id > 4294967295)
        throw new TypeError("Expected positive window ID");
      const methods = ["inspect", "readParameters", "findControl", "setParameter", "verify",
                       "learnWindow", "analyzeRegion", "diff", "analyzeAudio", "undoParameter"];
      const batch = async requests => {
        if (!Array.isArray(requests) || !requests.length || requests.length > 16 ||
            requests.some(r => !r || !methods.includes(r.op)))
          throw new TypeError("Invalid local operation batch");
        const steps = [["window", String(id)], ...requests.map(r => ["local", JSON.stringify(r)])];
        return (await run(steps, {speed:"instant"})).local;
      };
      const api = {batch, profile:async () => (await batch([{op:"inspect",profile:true}]))[0]};
      api.map = async (query = "", options = {}) =>
        (await batch([{...options,op:"inspect",map:true,query}]))[0];
      // Remember only successful routes on this handle. Never turn a fuzzy hit into a write.
      const routes = new Map();
      api.observe = async (name, options = {}) => {
        if (typeof name !== "string" || !name.trim()) throw new TypeError("Expected control name");
        const {profile,playback=false} = options;
        const key = JSON.stringify([name,profile?.plugin,profile?.version,profile?.scale]);
        const history = routes.get(key) ?? {ax:0, visual:0, misses:0};
        const remember = (via, value) => {
          history[via]++;
          if (!routes.has(key) && routes.size >= 64) routes.delete(routes.keys().next().value);
          routes.set(key,history);
          return {via,value};
        };
        const visual = async () => {
          if (!profile?.plugin || !profile.version || !(profile.scale > 0) || playback)
            throw new Error("Verified profile required outside playback");
          const r = await api.readParameters({plugin:profile.plugin,version:profile.version,scale:profile.scale,name});
          return remember("visual",r);
        };
        if (playback) {
          const r = await api.readParameters({names:[name],playback:true});
          return remember("ax",r[name]);
        }
        if (history.visual > history.ax && history.visual % 8 !== 0) {
          try { return await visual(); }
          catch (err) {
            routes.delete(key);
            if (!String(err).includes("Profile missing or changed")) throw err;
            const retry = await api.readParameters({name,fresh:true,limit:2});
            const item = retry.items[0];
            if (retry.total !== 1 || item?.name !== name || (item.value ?? item.display) == null)
              throw err;
            history.visual = 0;
            return remember("ax",item.value ?? item.display);
          }
        }
        const page = await api.readParameters({name,limit:2});
        if (page.total > 1) throw new Error("Ambiguous control");
        const item = page.items[0];
        if (item && item.name === name && (item.value ?? item.display) != null)
          return remember("ax",item.value ?? item.display);
        history.misses++;
        return visual();
      };
      api.routes = () => Array.from(routes, ([key,stats]) => ({name:JSON.parse(key)[0],...stats}));
      for (const op of methods) {
        api[op] = async (options = {}) => (await batch([{...options, op}]))[0];
      }
      api.findControl = async name => (await batch([{op:"findControl", name}]))[0];
      api.setParameter = async (name, value, options = {}) =>
        (await batch([{...options, op:"setParameter", name, value}]))[0];
      api.verify = async (name, value, options = {}) =>
        (await batch([{...options, op:"verify", name, value}]))[0];
      return Object.freeze(api);
    }
  });
};
obj.desktop = Object.freeze({app: desktopApp});
