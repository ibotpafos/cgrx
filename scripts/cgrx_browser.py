"""One private Chrome context per native Code Mode connection."""
import base64
import json
from pathlib import Path
import subprocess
import tempfile
import re
import signal
import sys
from urllib.parse import urlsplit

from playwright.sync_api import Error, expect, sync_playwright


def origin(url):
    parsed = urlsplit(url)
    if (parsed.scheme not in ("https", "http") or not parsed.hostname
            or parsed.username is not None or parsed.password is not None
            or "\\" in url or any(ord(c) < 32 for c in url)):
        raise ValueError("Expected HTTP(S) URL without credentials")
    return parsed.scheme, parsed.hostname, parsed.port or (443 if parsed.scheme == "https" else 80)


policy = sys.argv[1].strip()
ALLOWED = None if policy == "*" else {origin(url.strip()) for url in policy.split(",")}


def allowed(url):
    site = origin(url)
    return ALLOWED is None or site in ALLOWED


SIZES = {"open": 2, "new": 2, "tab": 2, "tabs": 1, "closeTab": 1, "list": 1, "scroll": 2,
         "click": 3, "fill": 3, "wait": 2, "verify": 2, "check": 5}


def validate(args):
    steps = args.get("steps")
    if args.get("speed","fast") not in ("fast","instant","demo"):
        raise ValueError("Invalid speed")
    if set(args) - {"steps","speed"} or not isinstance(steps, list) or not 1 <= len(steps) <= 32:
        raise ValueError("Expected 1-32 steps")
    for step in steps:
        if (not isinstance(step, list) or not step
                or not all(isinstance(s, str) and len(s) <= 4096 for s in step)):
            raise ValueError("Invalid browser step")
        op = step[0]
        if len(step) != SIZES.get(op) and not (op == "click" and len(step) == 4):
            raise ValueError("Invalid browser step")
        if op in ("new", "open") and not allowed(step[1]):
            raise ValueError("Origin not configured")
        if op == "tab" or (op == "click" and len(step) == 4):
            if not step[-1].isdecimal() or int(step[-1]) < 1:
                raise ValueError("Expected a positive index")
        if op == "scroll" and step[1] not in ("top", "up", "down", "bottom"):
            raise ValueError("Invalid scroll direction")
        if op == "verify" and not step[1].strip():
            raise ValueError("Expected text prefix")
        if op == "check" and step[3] not in ("aria-expanded", "aria-pressed", "aria-selected", "aria-checked"):
            raise ValueError("Expected an ARIA state attribute")
    return steps


def route_request(route):
    # Never attach to a user's existing profile. Restrict document navigation,
    # including popup documents. Subresources can still use the site's CDNs.
    if route.request.is_navigation_request():
        try:
            if not allowed(route.request.url):
                return route.abort()
        except ValueError:
            return route.abort()
    route.continue_()


# Fixed page-side code only. Never return field values or hidden controls.
VIEW = r"""els => {
 const result = [];
 for (const e of els) {
   const r=e.getBoundingClientRect();
   if (r.width<=1 || r.height<=1 || r.right<=0 || r.bottom<=0 ||
       r.left>=innerWidth || r.top>=innerHeight ||
       e.closest('[inert],[aria-hidden=true]') || e.matches('input[type=password],input[type=hidden]') ||
       !e.checkVisibility({opacityProperty:true,visibilityProperty:true})) continue;
   const name=(e.getAttribute('aria-label') || e.labels?.[0]?.innerText ||
               e.innerText || e.getAttribute('placeholder') || e.title || '').trim().replace(/\s+/g,' ');
   if (!name) continue;
   const role=e.getAttribute('role') || ({A:'link',BUTTON:'button',INPUT:'textbox',TEXTAREA:'textbox',
                SELECT:'combobox',SUMMARY:'summary'})[e.tagName] || 'heading';
   result.push([role,name.slice(0,120)]);
   if (result.length>48) break;
 }
 return result;
}"""


def cursor_art():
    source = Path.home()/".local/share/cgrx/Artwork/CUACursor.tiff"
    if source.is_file():
        with tempfile.TemporaryDirectory() as tmp:
            png = Path(tmp)/"cursor.png"
            if subprocess.run(["/usr/bin/sips","-s","format","png",source,"--out",png],
                              stdout=subprocess.DEVNULL).returncode == 0:
                return base64.b64encode(png.read_bytes()).decode()


POINT = r"""async (el, [speed, art]) => {
    const rect = el ? el.getBoundingClientRect() : {left:0,top:0,right:innerWidth,bottom:innerHeight};
    const x = (Math.max(0,rect.left)+Math.min(innerWidth,rect.right))/2 - 5;
    const y = (Math.max(0,rect.top)+Math.min(innerHeight,rect.bottom))/2 - 5;
    let pointer = window.__cgrxPointer;
    if (!pointer?.isConnected) {
        pointer = window.__cgrxPointer = document.createElement('canvas');
        pointer.dataset.cgrxPointer = '';
        pointer.setAttribute('aria-hidden','true');
        pointer.width = pointer.height = 28;
        pointer.style.cssText = 'all:initial;position:fixed;top:0;left:0;pointer-events:none;z-index:2147483647';
        const ctx = pointer.getContext('2d');
        if (art) {
            const bytes = Uint8Array.from(atob(art), c => c.charCodeAt(0));
            const bitmap = await createImageBitmap(new Blob([bytes],{type:'image/png'}));
            ctx.drawImage(bitmap,0,0,28,28);
            bitmap.close();
        } else {
            const arrow = new Path2D('M5 5 L23 13 L15 15 L12 23 Z');
            ctx.fillStyle = '#6554ee'; ctx.fill(arrow);
            ctx.strokeStyle = 'white'; ctx.stroke(arrow);
        }
        pointer.style.transform = 'translate(50vw,50vh)';
        document.documentElement.append(pointer);
    }
    const start = pointer.getBoundingClientRect();
    const d = Math.hypot(x-start.x,y-start.y);
    const ms = speed === 'demo' ? Math.min(400,160+d/0.9) : Math.min(80,30+d/3.6);
    const from = pointer.style.transform;
    const transform = 'translate('+x+'px,'+y+'px)';
    pointer.style.transform = transform;
    if (speed !== 'instant' && d > 1 && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
        await pointer.animate([{transform:from},{transform}], {
            duration:ms, easing:'cubic-bezier(.333,0,.667,1)'
        }).finished;
    }
}"""


class Browser:
    def __init__(self, driver):
        self.chrome = driver.chromium.launch(channel="chrome", headless=False, chromium_sandbox=True)
        self.context = self.chrome.new_context(viewport={"width":1280,"height":720},
                                               accept_downloads=False, service_workers="block")
        self.context.set_default_timeout(4000)
        self.context.route("**/*", route_request)
        self.page = None
        self.art = cursor_art()
        self.context.add_init_script(
            "if (self === top) addEventListener('DOMContentLoaded', () => ("
            + POINT + ")(null, " + json.dumps(["instant",self.art]) + "), {once:true});"
        )

    def run(self, args):
        steps = validate(args)
        result = {"done": len(steps)}
        for i, step in enumerate(steps, 1):
            try:
                self.do(step, result, args.get("speed","fast"))
            except (Error, AssertionError, ValueError, IndexError) as err:
                reason = str(err) if isinstance(err, ValueError) else "check failed or target unavailable/ambiguous"
                raise ValueError(f"Step {i} ({step[0]}): {reason}") from None
        return result

    def point(self, target, speed):
        target.scroll_into_view_if_needed()
        target.evaluate(POINT, [speed, self.art])

    def do(self, step, result, speed):
        op = step[0]
        pages = self.context.pages
        if op == "tabs":
            result["tabs"] = [[i, p.title()[:100] if allowed(p.url) else "blocked"]
                              for i,p in enumerate(pages, 1)]
            return
        if op == "tab":
            self.page = pages[int(step[1])-1]
            self.page.bring_to_front()
            return
        if op in ("open","new"):
            if op == "new" or self.page not in pages:
                self.page = self.context.new_page()
            response = self.page.goto(step[1], wait_until="domcontentloaded", timeout=15000)
            if response and not response.ok:
                raise ValueError(f"HTTP {response.status}")
        page = self.page
        if page not in self.context.pages:
            raise ValueError("Open or select a tab first")
        if op == "closeTab":
            page.close()
            self.page = next(iter(self.context.pages), None)
            return
        if not allowed(page.url):
            raise ValueError("Unexpected origin")
        if op == "list":
            rows = page.locator("a[href],button,input,textarea,select,summary,h1,h2,h3,[role=button],[role=link],[role=tab]").evaluate_all(VIEW)
            result["controls"] = rows[:48]
            result["truncated"] = len(rows)>48
        elif op == "scroll":
            page.evaluate("""direction => {
                const y = {top: 0, bottom: document.documentElement.scrollHeight,
                           up: scrollY - innerHeight * .8, down: scrollY + innerHeight * .8};
                window.scrollTo({top: y[direction], behavior: 'instant'});
            }""", step[1])
        elif op == "wait":
            page.get_by_text(step[1], exact=True).wait_for(state="visible")
        elif op == "verify":
            page.wait_for_function(r"""prefix => document.body?.innerText.split(/\r?\n/)
                                   .some(line => line.trimStart().startsWith(prefix))""", arg=step[1])
        elif op == "fill":
            field = page.get_by_label(step[1], exact=True)
            if field.get_attribute("type") in ("password","file","hidden"):
                raise ValueError("Unsupported field")
            self.point(field, speed)
            field.fill(step[2])
        elif op in ("check","click"):
            if step[1] == "summary":
                target = page.locator("summary").filter(has_text=re.compile(r"^\s*" + re.escape(step[2]) + r"\s*$"))
            else:
                target = page.get_by_role(step[1], name=step[2], exact=True)
            if op == "check":
                expect(target).to_have_attribute(step[3], step[4], timeout=4000)
            else:
                if len(step) == 4:
                    target = target.nth(int(step[3])-1)
                self.point(target, speed)
                target.click()
                if not page.is_closed():
                    page.wait_for_load_state("domcontentloaded", timeout=15000)


with sync_playwright() as driver:
    session = Browser(driver)
    try:
        for line in sys.stdin:
            signal.alarm(40)
            try:
                answer = session.run(json.loads(line))
            except ValueError as exc:
                answer = {"error": str(exc)}
            finally:
                signal.alarm(0)
            print(json.dumps(answer, ensure_ascii=False), flush=True)
    finally:
        session.chrome.close()
