# SPDX-License-Identifier: MIT
"""A tiny W3C WebDriver client (tauri-driver on 127.0.0.1:4444), standard
library only."""
import base64
import json
import time
import urllib.request

W3C_ELEMENT = "element-6066-11e4-a52f-4a5b5c94a1a3"


class Session:
    def __init__(self, app, url="http://127.0.0.1:4444"):
        self.url = url
        caps = {"capabilities": {"alwaysMatch": {"tauri:options": {"application": app}}}}
        for _ in range(50):
            try:
                r = self._req("POST", "/session", caps)
                break
            except OSError:
                time.sleep(0.2)
        else:
            raise RuntimeError("tauri-driver did not answer")
        self.sid = r["value"]["sessionId"]

    def _req(self, method, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.url + path, data=data, method=method,
                                     headers={"Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=120) as f:
            return json.loads(f.read() or b"{}")

    def cmd(self, method, path, body=None):
        return self._req(method, "/session/%s%s" % (self.sid, path), body)["value"]

    def js(self, script, *args):
        return self.cmd("POST", "/execute/sync", {"script": script, "args": list(args)})

    def find(self, css):
        return self.cmd("POST", "/element", {"using": "css selector", "value": css})[W3C_ELEMENT]

    def click(self, css):
        self.cmd("POST", "/element/%s/click" % self.find(css), {})

    def click_text(self, text, tag="button"):
        """Clicks the first <tag> whose text contains `text`."""
        ok = self.js(
            "const t=arguments[0];const b=[...document.querySelectorAll(arguments[1])]"
            ".find(e=>e.textContent.includes(t)&&!e.disabled);if(!b)return false;b.click();return true;",
            text, tag)
        if not ok:
            raise RuntimeError("no %s with %r" % (tag, text))

    def wait(self, cond_js, timeout=60, *args):
        end = time.time() + timeout
        while time.time() < end:
            v = self.js(cond_js, *args)
            if v:
                return v
            time.sleep(0.1)
        raise TimeoutError(cond_js)

    def wait_text(self, text, timeout=60):
        return self.wait("return document.body.innerText.includes(arguments[0])", timeout, text)

    def screenshot(self, path):
        png = base64.b64decode(self.cmd("GET", "/screenshot"))
        with open(path, "wb") as f:
            f.write(png)

    def close(self):
        try:
            self._req("DELETE", "/session/" + self.sid)
        except OSError:
            pass
