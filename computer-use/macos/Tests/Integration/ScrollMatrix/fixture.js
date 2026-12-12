const {app, BrowserWindow, screen} = require('electron');
const fs = require('fs');
app.setPath('userData', process.env.PROFILE);
app.setActivationPolicy('accessory');
app.commandLine.appendSwitch('disable-background-networking');
setTimeout(() => app.exit(), 13000);
app.whenReady().then(async () => {
  const b = screen.getAllDisplays().find(d => d.id === Number(process.env.DISPLAY_ID)).bounds;
  const w = new BrowserWindow({
    title: 'Strict Scroll electron', show: false, width: 400, height: 300,
    x: b.x + Math.round(b.width/2) - 200, y: b.y + Math.round(b.height/2) - 150,
    webPreferences: {sandbox: true, contextIsolation: true, nodeIntegration: false},
  });
  app.setAccessibilitySupportEnabled(true);
  const rows = Array.from({length: 100}, (_, i) => `<div>Row ${i}</div>`).join('');
  const clicks = process.env.CLICK_MATRIX === '1';
  const html = clicks ? `<title>Strict Scroll electron</title>
    <button style="position:fixed;inset:0">Click fixture</button>
    <script>window.hits=[0,0,0,0];const button=document.querySelector('button');
    button.onclick=()=>hits[0]++;button.ondblclick=()=>hits[1]++;
    button.oncontextmenu=e=>{e.preventDefault();hits[2]++}</script>` : '<title>Strict Scroll electron</title><style>body{margin:0}div{height:30px}</style>' + rows;
  await w.loadURL('data:text/html;charset=utf-8,' + encodeURIComponent(html));
  w.showInactive();
  setInterval(async () => {
    if (fs.existsSync(process.env.STATE + '.stop')) return app.exit();
    const s = await w.webContents.executeJavaScript(clicks ? 'window.hits' : '[scrollY,document.documentElement.scrollHeight-innerHeight]');
    fs.writeFileSync(process.env.STATE, s.join(' '));
  }, 45);
});
