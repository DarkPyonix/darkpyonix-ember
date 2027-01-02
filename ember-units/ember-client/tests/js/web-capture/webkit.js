// Runs a script in a page in the system's WebKit, without a window, and prints its value:
//   osascript -l JavaScript webkit.js <page.html> <script.js>
ObjC.import('WebKit');
function run([page, script]) {
  const read = (path) => ObjC.unwrap($.NSString.stringWithContentsOfFileEncodingError(path, $.NSUTF8StringEncoding, null));
  const wait = (done) => {
    for (let n = 0; n < 200 && !done(); n++) $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.05));
  };
  const view = $.WKWebView.alloc.initWithFrame($.NSMakeRect(0, 0, 800, 600));
  const ask = (text) => {
    let out;
    view.evaluateJavaScriptCompletionHandler(text, (value, error) => {
      out = error.isNil() ? { value: ObjC.deepUnwrap(value) } : { error: JSON.stringify(ObjC.deepUnwrap(error.userInfo)) };
    });
    wait(() => out);
    return out || { error: 'no answer' };
  };
  view.loadHTMLStringBaseURL(read(page), $.NSURL.URLWithString('http://localhost/sub/page.html'));
  wait(() => !view.loading && ask("document.readyState === 'complete' && document.getElementById('made').naturalWidth > 0").value);
  const out = ask(read(script));
  if (out.error) throw new Error(out.error);
  return out.value;
}
