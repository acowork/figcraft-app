//! Serve `/ui/` and inject the ACowork theme/openFile/save bridge into HTML.
//!
//! The upstream `figcraft-web` `index.html` is not edited. The adapter rewrites
//! the response so the sandboxed iframe can listen for `{channel:"acowork"}`
//! postMessage (ADR-118 / design doc 35). Saves ride the reverse direction: the
//! page captures them through the `?control` API (the iframe is cross-origin to
//! the app's own host protocol, so `?host=parent` is not usable here) and posts
//! each one back as `saveFile` for the Desktop Save As dialog.

use axum::body::{Body, to_bytes};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

/// Marker attribute so a page is only rewritten once.
const BRIDGE_MARK: &str = "data-acowork-bridge";

/// Breaks `color-scheme` inheritance from the ACowork shell (`html.dark` would
/// otherwise make the iframe report `prefers-color-scheme: dark` and mint a
/// black Untitled page before the theme message arrives).
const BRIDGE_STYLE: &str = r#"<style data-acowork-bridge="1">html,body{color-scheme:light;background:#f5f5f5;}</style>"#;

/// Injected into served HTML. Enables `?control` (so `window.figcraft` exists)
/// then maps ACowork theme / openFile messages onto the page command API, asks
/// the host to pick a file the engine will not let this page pick, and forwards
/// the app's saves (kept in the page by `captureDownloads`) back to the host as
/// `saveFile` messages.
const BRIDGE_SCRIPT: &str = r##"<script data-acowork-bridge="1">
(function(){
  var u=new URL(location.href);
  if(!u.searchParams.has("control")){
    u.searchParams.set("control","1");
    location.replace(u.pathname+u.search+u.hash);
    return;
  }
  function setScheme(dark){
    var s=dark?"dark":"light";
    document.documentElement.style.colorScheme=s;
    document.body.style.background=dark?"#2c2c2c":"#f5f5f5";
  }
  var lastTheme=null, themeTimer=null, lastCmd=null;
  function applyTheme(d){
    if(d&&d.channel==="acowork"&&d.type==="theme") lastTheme=d;
    if(!lastTheme)return;
    var dark=lastTheme.theme==="dark";
    setScheme(dark);
    function tryApply(){
      var f=window.figcraft;
      if(!f||typeof f.execute!=="function")return false;
      var cmd=dark?"view.themeDark":"view.themeLight";
      if(cmd===lastCmd)return true;
      try{f.execute(cmd,{}); lastCmd=cmd;}catch(e){}
      return true;
    }
    if(tryApply()){
      if(themeTimer){clearInterval(themeTimer);themeTimer=null;}
      return;
    }
    if(!themeTimer) themeTimer=setInterval(function(){
      if(tryApply()&&themeTimer){clearInterval(themeTimer);themeTimer=null;}
    },200);
  }
  function post(msg){
    try{window.parent.postMessage(Object.assign({channel:"acowork"},msg),"*");}catch(e){}
  }
  // A hand-over is answered: `opened` once the app has the document, `openFailed`
  // with the app's own reason. An unacked hand-over is retried by the host, so a
  // delivered id is remembered and never opened twice.
  var handled={},handledCount=0;
  function markHandled(id){
    if(handledCount>16){handled={};handledCount=0;}
    handled[id]=true;handledCount++;
  }
  // Bridge messages can land before the wasm has installed `window.figcraft`
  // (this script answers the host as soon as it runs, the API arrives with the
  // instance), so a hand-over waits for it rather than being dropped.
  // This is the host offering a document the page never asked for (a workspace
  // file opened from the gallery): the app's own entry takes it.
  function deliver(d){
    var id=(d.id===undefined||d.id===null)?null:d.id;
    if(id!==null&&handled[id])return;
    if(id!==null)markHandled(id);
    var bytes=d.bytes;
    if(!(bytes instanceof Uint8Array))bytes=new Uint8Array(bytes||[]);
    var name=d.name||"document.figcraft";
    var ack=function(ok,e){
      if(id===null)return;
      post(ok?{type:"opened",id:id}:{type:"openFailed",id:id,error:String(e&&(e.message||e)||"the app refused the document")});
    };
    var waited=0;
    var t=setInterval(function(){
      var f=window.figcraft;
      if(f&&typeof f.openFile==="function"){
        clearInterval(t);
        try{Promise.resolve(f.openFile(name,bytes)).then(function(){ack(true)},function(e){ack(false,e)});}catch(e){ack(false,e)}
        return;
      }
      waited+=200;
      if(waited>=20000){clearInterval(t);ack(false,new Error("the app never finished starting"));}
    },200);
  }
  // The host picks the file when the engine will not let this page do it:
  // WKWebView honours a chooser only while the window still holds its user
  // activation, and egui clicks from a later animation frame, so the click is
  // dropped and no panel appears (WebView2 is lenient — the same build behaves
  // differently per platform). The browser's own click stays in charge unless the
  // host says it serves `openRequest`: an older host would answer nothing and the
  // app would lose a picker that works.
  var hostCanOpen=false,pick=null,pickSeq=0;
  var inputClick=window.HTMLInputElement?window.HTMLInputElement.prototype.click:null;
  function endPick(){
    if(!pick)return;
    clearTimeout(pick.timer);
    var input=pick.input;
    pick=null;
    // The app's own pick stays outstanding until its input closes; a pending one
    // blocks every later pick, so close it even though the file never came.
    try{input.dispatchEvent(new Event("cancel"));}catch(e){}
  }
  // The answer to a pick this page asked for goes back *through that input*: the
  // engine built it, the engine reads `input.files` and routes the contents to
  // whoever was waiting (File > Open, the colour panel's Choose image, an
  // import). Handing the bytes to a fixed entry instead would answer every
  // dialog with the wrong one — so this page never decides what a pick was for.
  function fillPick(d){
    var p=pick;
    pick=null;
    if(!p)return;
    clearTimeout(p.timer);
    markHandled(p.id);
    var input=p.input,name=d.name||"document.figcraft",bytes=d.bytes;
    if(!(bytes instanceof Uint8Array))bytes=new Uint8Array(bytes||[]);
    var ok=false;
    try{
      var dt=new DataTransfer();
      dt.items.add(new File([bytes],name));
      input.files=dt.files;
      ok=input.files.length===1&&input.files[0].name===name;
    }catch(e){ok=false;}
    if(!ok){
      // A build that will not accept an outside file says so and closes its own
      // dialog: a silent drop would leave the app waiting for a pick nobody answers.
      try{input.dispatchEvent(new Event("cancel"));}catch(e){}
      post({type:"openFailed",id:p.id,error:"this app build cannot take a host-picked file"});
      return;
    }
    // The engine settles a pick on the page getting its focus back, and reads the
    // file from a `change`; a hidden input has to be focusable for that to land.
    try{input.focus();}catch(e){}
    input.dispatchEvent(new Event("change"));
    post({type:"opened",id:p.id});
  }
  if(inputClick){
    window.HTMLInputElement.prototype.click=function(){
      if(this.type!=="file"||!hostCanOpen)return inputClick.call(this);
      if(pick)endPick();
      var id="host-"+(++pickSeq);
      pick={id:id,input:this,timer:setTimeout(endPick,60000)};
      post({type:"openRequest",id:id,accept:this.accept||""});
    };
  }
  function applyHost(d){
    if(!d||d.channel!=="acowork")return;
    if(d.type==="caps"){hostCanOpen=(d.features||[]).indexOf("openRequest")>=0;return;}
    if(d.type==="openCancelled"){if(!d.id||!pick||pick.id===d.id)endPick();return;}
    if(d.type!=="openFile")return;
    var id=(d.id===undefined||d.id===null)?null:d.id;
    // A retried hand-over must not open the same document twice.
    if(id!==null&&handled[id])return;
    if(pick&&pick.id===id){fillPick(d);return;}
    deliver(d);
  }
  // Save forwarding: the wasm's own host bridge needs a same-origin parent, which an
  // ACowork iframe is not, so keep saves in the page instead and post each new file up
  // as `saveFile` (saveAs: the canvas binds no workspace file, the user always picks).
  var saveTimer=null,captured={};
  function pollSaves(){
    var f=window.figcraft;
    if(!f||typeof f.files!=="function"||typeof f.readFile!=="function")return;
    Promise.resolve(f.files()).then(function(list){
      list.forEach(function(entry){
        if(captured[entry.path]===entry.size)return;
        captured[entry.path]=entry.size;
        Promise.resolve(f.readFile(entry.path)).then(function(b){
          if(!(b instanceof Uint8Array)) b=new Uint8Array(b||[]);
          try{post({type:"saveFile",name:entry.path,bytes:b,saveAs:true});}catch(e){}
        }).catch(function(){});
      });
    }).catch(function(){});
  }
  function startCapture(){
    var f=window.figcraft;
    if(!f||typeof f.captureDownloads!=="function")return;
    try{f.captureDownloads(true);}catch(e){return;}
    if(!saveTimer) saveTimer=setInterval(pollSaves,400);
  }
  var captureTimer=setInterval(function(){
    if(window.figcraft&&typeof window.figcraft.captureDownloads==="function"){clearInterval(captureTimer);startCapture();}
  },300);
  window.addEventListener("message",function(e){applyTheme(e.data);applyHost(e.data);});
  // `hello` with the bridge version: it is what gets the host to retry an
  // unacknowledged hand-over and to show the app's refusal instead of swallowing it.
  post({type:"hello",bridge:2});
})();
</script>"##;

/// Insert the ACowork bridge script into an HTML document.
pub fn inject_acowork_bridge(html: &str) -> String {
    if html.contains(BRIDGE_MARK) {
        return html.to_string();
    }
    let snippet = format!("{BRIDGE_STYLE}{BRIDGE_SCRIPT}");
    if let Some(i) = find_ci(html, "</head>") {
        return format!("{}{}{}", &html[..i], snippet, &html[i..]);
    }
    if let Some(i) = find_ci(html, "<body")
        && let Some(gt) = html[i..].find('>')
    {
        let at = i + gt + 1;
        return format!("{}{}{}", &html[..at], snippet, &html[at..]);
    }
    format!("{html}{snippet}")
}

fn find_ci(hay: &str, needle: &str) -> Option<usize> {
    hay.to_ascii_lowercase().find(&needle.to_ascii_lowercase())
}

pub fn should_inject_html(path: &str, content_type: Option<&str>) -> bool {
    let path_l = path.to_ascii_lowercase();
    if path_l.ends_with(".js")
        || path_l.ends_with(".mjs")
        || path_l.ends_with(".wasm")
        || path_l.ends_with(".css")
        || path_l.ends_with(".png")
        || path_l.ends_with(".svg")
    {
        return false;
    }
    if path_l.ends_with(".html") || path_l.ends_with('/') || path_l.ends_with("/ui") {
        return true;
    }
    content_type.is_some_and(|ct| ct.to_ascii_lowercase().contains("text/html"))
}

/// After ServeDir: CORS / wasm types, and HTML bridge injection.
pub async fn ui_response_layer(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let path = req.uri().path().to_string();
    let mut response = next.run(req).await;
    crate::apply_asset_headers(&path, &mut response);
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    if !should_inject_html(&path, content_type.as_deref()) {
        return response;
    }
    inject_html_response(response).await
}

async fn inject_html_response(response: Response) -> Response {
    let status = response.status();
    let mut headers = response.headers().clone();
    let Ok(bytes) = to_bytes(response.into_body(), 2 * 1024 * 1024).await else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let original = String::from_utf8_lossy(&bytes);
    let injected = inject_acowork_bridge(&original);
    headers.remove(header::CONTENT_LENGTH);
    if headers.get(header::CONTENT_TYPE).is_none()
        && let Ok(v) = HeaderValue::from_str("text/html; charset=utf-8")
    {
        headers.insert(header::CONTENT_TYPE, v);
    }
    // The served page is not the packaged file: the bridge script is woven in here, so this
    // response's identity belongs to the running binary, not to a URL. A response with only
    // `Last-Modified` and no `Cache-Control` is *heuristically* fresh (engines take ~10% of the
    // age since modification), so a WebView that has once loaded the entry answers the next
    // hours of loads from its cache without asking — and a package reinstalled under the same
    // version, whose assets are byte-new but whose URL is unchanged, keeps running the old
    // bridge. `no-cache` costs one conditional request per frame (this server does answer
    // `If-Modified-Since` with 304) and is what makes a reinstall take effect at once. Hashed
    // assets stay cacheable: their names are their content.
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    let mut rebuilt = Response::new(Body::from(injected));
    *rebuilt.status_mut() = status;
    *rebuilt.headers_mut() = headers;
    rebuilt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injects_once_before_head_close() {
        let html = "<html><head><title>x</title></head><body></body></html>";
        let out = inject_acowork_bridge(html);
        assert!(out.contains(BRIDGE_MARK));
        assert!(out.contains("view.themeDark"));
        assert!(out.contains("openFile"));
        assert!(out.contains("captureDownloads(true)"));
        assert!(out.contains("type:\"saveFile\""));
        assert!(out.contains("color-scheme:light"));
        // Bridge v2: announce the version, answer every hand-over, and ask the
        // host for a file the engine will not let the page pick.
        assert!(out.contains("type:\"hello\",bridge:2"));
        assert!(out.contains("type:\"opened\""));
        assert!(out.contains("type:\"openFailed\""));
        assert!(out.contains("type:\"openRequest\""));
        assert!(out.contains("HTMLInputElement.prototype.click"));
        let again = inject_acowork_bridge(&out);
        assert_eq!(
            out.matches(BRIDGE_MARK).count(),
            again.matches(BRIDGE_MARK).count()
        );
    }

    #[test]
    fn skips_scripts_and_wasm() {
        assert!(!should_inject_html("/ui/app.js", Some("text/javascript")));
        assert!(!should_inject_html("/ui/app.wasm", Some("application/wasm")));
        assert!(should_inject_html("/ui/", Some("text/html")));
        assert!(should_inject_html("/ui/index.html", None));
    }
}
