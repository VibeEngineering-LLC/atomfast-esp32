const form=document.getElementById("station");
const save=document.getElementById("save");
const result=document.getElementById("result");
const wifi=document.getElementById("wifi");
const errors={
  bad_network:"Проверьте название сети (1–32 байта UTF-8) и пароль (8–63 печатных символа ASCII или 64 шестнадцатеричные цифры).",
  busy:"Шлюз занят. Повторите настройку позже.",
  catalog_full:"Нет места для настроек.",
  recovery:"Нужно восстановить хранилище. Проверьте состояние шлюза.",
  storage:"Не удалось сохранить настройки в памяти шлюза.",
  csrf:"Обновите страницу для подтверждения сеанса."
};
let polling=false,closing=false,acceptedToken=null,revision=null;
const checkRevision=v=>typeof v==="string"&&/^(0|[1-9][0-9]{0,19})$/.test(v)&&BigInt(v)<=18446744073709551615n;
async function request(path,options={}){
  const response=await fetch(path,{cache:"no-store",signal:AbortSignal.timeout(7000),...options});
  const data=await response.json();
  if(!response.ok||data.ok===false){
    const error=Error(response.status===412?"Настройки изменились. Обновите страницу и проверьте сеть.":errors[data.error]||"Запрос отклонён, HTTP "+response.status);
    error.retryInput=response.status===400||response.status===409;
    throw error;
  }
  return data;
}
async function session(){
  const {token}=await request("/api/csrf-token");
  if(!/^[0-9a-f]{32}$/.test(token))throw Error(errors.csrf);
  return token;
}
async function status(){
  if(polling||document.hidden||(save.disabled&&!acceptedToken))return;
  polling=true;
  try{
    const waiting=acceptedToken;
    const s=await request("/api/status");
    // A pending submission must not be unlocked by an old status response.
    // A fresh boot supplies a new nonce if setup returns after a failed join.
    if(waiting&&Object.hasOwn(s,"station_ip")&&(await session())!==waiting){
      acceptedToken=null;
      revision=null;
      save.disabled=false;
      result.textContent=s.setup_closing?"":"Точка настройки снова доступна. Проверьте название сети и пароль.";
    }
    if(save.disabled)return;
    if(revision===null&&checkRevision(s.wifi_rev))revision=s.wifi_rev;
    closing=s.setup_closing;
    wifi.textContent=!closing?"Точка настройки":s.station_ip
      ?"Точка настройки закрывается. В сети Wi-Fi откройте http://"+s.station_ip+"/system"
      :"Точка настройки закрывается. Проверьте адрес шлюза в сети Wi-Fi.";
  }catch{
    // Keep the last address visible when the access point goes away.
    if(!save.disabled&&!closing)wifi.textContent="Нет ответа шлюза. Проверьте подключение.";
  }finally{polling=false}
}
form.onsubmit=async event=>{
  event.preventDefault();
  if(save.disabled||!confirm("Сохранить сеть и перезапустить шлюз?"))return;
  save.disabled=true;
  result.textContent="";
  const {ssid,pass}=form.elements;
  const body=JSON.stringify({ssid:ssid.value,pass:pass.value});
  pass.value="";
  try{
    if(revision===null)throw Error("Обновите страницу и дождитесь чтения настроек.");
    const token=await session();
    const data=await request("/api/connect",{method:"POST",body,
      headers:{"Content-Type":"application/json","X-CSRF-Token":token,"If-Match":'"'+revision+'"'}});
    if(data.ok!==true)throw Error("Проверьте состояние шлюза перед повтором.");
    if(data.changed===false){
      save.disabled=false;
      result.textContent="Эта сеть уже сохранена. Перезапуск не требуется.";
      return;
    }
    acceptedToken=token;
    wifi.textContent="Настройки сохранены. После перезапуска проверьте подключение в новой сети.";
  }catch(e){
    result.textContent=e.name==="Error"?e.message:"Нет подтверждения. Проверьте состояние шлюза перед повтором.";
    if(e.retryInput)save.disabled=false;
    else result.textContent+=" Обновите страницу и сверьте состояние шлюза.";
  }
};
save.disabled=false;
status();
setInterval(status,2000);
