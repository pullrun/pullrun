(function(){
  'use strict';
  var root=document.documentElement;
  var btn=document.getElementById('theme-toggle');
  function setTheme(t){root.setAttribute('data-theme',t);try{localStorage.setItem('pullrun-theme',t)}catch(e){};if(btn)btn.setAttribute('aria-label',t==='dark'?'Switch to light theme':'Switch to dark theme')}
  if(btn){btn.addEventListener('click',function(){setTheme(root.getAttribute('data-theme')==='dark'?'light':'dark')});setTheme(root.getAttribute('data-theme')||'light')}
  var menu=document.getElementById('menu-toggle'),panel=document.getElementById('mobile-menu');
  function close(){if(!panel)return;panel.classList.remove('open');if(menu){menu.setAttribute('aria-expanded','false');menu.setAttribute('aria-label','Open menu')}}
  if(menu&&panel){menu.addEventListener('click',function(){var o=panel.classList.toggle('open');menu.setAttribute('aria-expanded',String(o));menu.setAttribute('aria-label',o?'Close menu':'Open menu')});panel.querySelectorAll('a').forEach(function(a){a.addEventListener('click',close)});document.addEventListener('keydown',function(e){if(e.key==='Escape')close()})}
  var bar=document.querySelector('.progress span');if(bar){var update=function(){var d=document.documentElement;var max=d.scrollHeight-d.clientHeight;bar.style.width=(max>0?(d.scrollTop/max*100):0)+'%'};addEventListener('scroll',update,{passive:true});update()}
})();
