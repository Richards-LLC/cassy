const __vite__mapDeps=(i,m=__vite__mapDeps,d=(m.f||(m.f=["chunk-LTYQZ5U5-DFMDZLH7.js","chunk-FTXIJQGB-nrHdCfp7.js","chunk-7WLXJQOR-DQODvV5U.js","chunk-YUPSMAUO-BAtIWeqe.js","chunk-KHUP5TOH-6ko1PCWd.js","chunk-LLLWOAQD-9ESjzAIT.js","chunk-UWRPUF3N-DJhea5-r.js","chunk-2CHDFZHC-9bsP_4jz.js","chunk-PDMLSE6I-C_DhFDrM.js","chunk-NDSCUZ25-NxPtuk92.js","chunk-VSWIZJ7B-Ddt27iAc.js","chunk-DKTLEL5E-B7ILCVTH.js","chunk-ZZDR4CN3-CtZldqVh.js","chunk-IU7WZTP6-Bg8NTlLm.js","chunk-purify-es-BGCr_sdL.js","chunk-theme-specimen-BqQKTlFV.js","chunk-theme-specimen-B1eEij9d.css","chunk-S6DWMCK5-C3ce0AyS.js","chunk-G3MDBVQH-EkdejvdW.js","chunk-6DDU7VKX-DOaSOsWT.js","chunk-SXSLPWUD-BpNHrCxn.js","chunk-ZFRCZTLK-BmJSzXt6.js","chunk-CUSPXG5M-DW_bcJmZ.js","chunk-XLHPVVFU-B9FQa5hz.js","chunk-TR4WJQGX-B6uxRb43.js","chunk-45MVAN6X-uZkQo6o_.js","chunk-NMN3IKWL-D18FBsN9.js","chunk-JRCWTJEL-DdvRJzVp.js","chunk-RVARI57O-CXmrUIiS.js","chunk-WXKV2YEK-CTMNogee.js","chunk-EOJSJZXM-C79EuHKj.js","chunk-L74FQTH5-0-0Q_N06.js","chunk-G2OEIG6X-C02V7txK.js","chunk-STIOTUT7-o7sRRYV4.js","chunk-LFFXNLRS-DsJntrWE.js","chunk-YNX532HU-ChVUJVkP.js","chunk-5THPTBWS-D57irc_4.js","chunk-OHJ2EJXK-8Q4nOWOp.js","chunk-WM7NR6YK-B8pMbyrQ.js","chunk-D3L7O4X2-DI5envg5.js","chunk-OU2GIT2H-D4gmKOMU.js","chunk-CLQLV5VT-BT9CBb7F.js","chunk-EGADTWYV-CopLFi05.js","chunk-LBIZYCRR-CylyV9Hc.js","chunk-LAV4ZXOS-D5aiPh-A.js","chunk-J5J2NR2G-DHdwzCTW.js","chunk-63WH7YNF-OGGOKfKx.js","chunk-43YPWK3Q-2XYOPoq_.js","chunk-D5TW5CPZ-DOHpumWq.js","chunk-PJ7X32S5-B0AkdpMT.js","chunk-GXJ2T77W-Uneegcy9.js","chunk-RLLQ44NJ-7iTB7WxG.js","chunk-NMUA3R2D-oPdtXpTE.js","chunk-NY5A6PPW-i0s6XO6C.js","chunk-HX3UMAK7-DvCjimDD.js","chunk-46GJKBLZ-C6PjSHyw.js"])))=>i.map(i=>d[i]);
import{p as ct}from"./chunk-purify-es-BGCr_sdL.js";import{_ as g}from"./chunk-theme-specimen-BqQKTlFV.js";var y=class{constructor(e){this.message=e}message},et=64;function I(t,e,r){e==="__proto__"?Object.defineProperty(t,e,{value:r,enumerable:!0,writable:!0,configurable:!0}):t[e]=r}var gt=class{lines;i=0;constructor(e){this.lines=(e.includes("\r")?e.replace(/\r\n?/g,`
`):e).split(`
`)}skipBlank(){for(;this.i<this.lines.length;){let e=this.lines[this.i].trim();if(e!==""&&e[0]!=="#"&&e!=="---")break;this.i++}}indent(){let e=this.lines[this.i],r=0;for(;r<e.length&&e[r]===" ";)r++;if(e[r]==="	")throw new Error("YAML: tabs are not allowed for indentation");return r}},dt=/^[-+]?(?:0|[1-9][0-9]*)$/,ht=/^[-+]?0x[0-9a-fA-F]+$/,mt=/^[-+]?0o[0-7]+$/,pt=/^[-+]?0b[01]+$/,_t=/^[-+]?(?:[0-9][0-9]*(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][-+]?[0-9]+)?$/,wt=/[\s#:,[\]{}&*!|>'"%@`]/;function x(t){return t===" "||t==="	"||t===`
`||t==="\r"}function V(t){let e=t[0],r,i;if(e==='"'||e==="'"){let l=1;for(;;){if(l>=t.length)return null;let a=t[l];if(e==='"'&&a==="\\")l+=2;else if(a===e){if(e==='"'||t[l+1]!=="'")break;l+=2}else l++}for(r=l+1,i=r;x(t[i]);)i++;if(t[i]!==":")return null}else{if(e===void 0||wt.test(e)||e==="-"&&(t.length<2||x(t[1])||t[1]===":"||t[1]==="#"))return null;for(i=1;i<t.length&&t[i]!==":"&&t[i]!=="#";)i++;if(t[i]!==":")return null;for(r=i;x(t[r-1]);)r--}let n=i+1;if(n<t.length&&!x(t[n]))return null;for(;x(t[n]);)n++;return{key:t.slice(0,r),length:n}}function z(t){let e=t.trim();if(e===""||e==="~"||e==="null"||e==="Null"||e==="NULL")return null;if(e==="true"||e==="True"||e==="TRUE")return!0;if(e==="false"||e==="False"||e==="FALSE")return!1;let r=e[0];if(r!=="-"&&r!=="+"&&r!=="."&&(r<"0"||r>"9"))return e;if(dt.test(e)||_t.test(e))return Number(e);if(ht.test(e)||mt.test(e)||pt.test(e)){let i=e[0]==="-",n=Number(i||e[0]==="+"?e.slice(1):e);return i?-n:n}return/^[-+]?\.(?:inf|Inf|INF)$/.test(e)?e[0]==="-"?-1/0:1/0:/^\.(?:nan|NaN|NAN)$/.test(e)?NaN:e}var B={0:"\0",a:"\x07",b:"\b",t:"	",n:`
`,v:"\v",f:"\f",r:"\r",e:"\x1B"," ":" ",'"':'"',"/":"/","\\":"\\",N:"",_:" ",L:"\u2028",P:"\u2029"};function A(t){if(!t.includes(`
`))return t;let e=t.split(`
`),r=e.length-1;for(let i=0;i<=r;i++){let n=e[i],l=0,a=n.length;if(i>0)for(;l<a&&(n.charCodeAt(l)===32||n.charCodeAt(l)===9);)l++;if(i<r)for(;a>l&&(n.charCodeAt(a-1)===32||n.charCodeAt(a-1)===9);)a--;e[i]=n.slice(l,a)}return e.join(`
`).replace(/\n+/g,i=>i.length===1?" ":`
`.repeat(i.length-1))}function vt(t){if(!t.includes("\\"))return A(t);let e="",r=A(t.replace(/\\\n[ \t]*/g,""));for(let i=0;i<r.length;i++){let n=r[i];if(n!=="\\"){e+=n;continue}let l=r[++i];if(l==="x"||l==="u"||l==="U"){let a=l==="x"?2:l==="u"?4:8;e+=String.fromCodePoint(parseInt(r.slice(i+1,i+1+a),16)),i+=a}else if(l in B)e+=B[l];else throw new Error("YAML: unknown escape sequence")}return e}function _(t,e,r){for(;e<t.length;){let i=t[e];if(i===" "||i===`
`||i==="	"||i==="\r"||r)e++;else if(i==="#"&&(e===0||/\s/.test(t[e-1]))){let n=t.indexOf(`
`,e);e=n===-1?t.length:n}else break}return e}function F(t,e){if(!e)throw new Error("YAML: missed comma between flow collection entries");if(t===",")throw new Error("YAML: expected the node content, but found ','")}function b(t,e,r,i=0){if(i>et)throw new Error("YAML: nesting is too deep");e=_(t,e,!1);let n=t[e];if(n==="{"){let a={};e++;let o=!0;for(;;){if(e=_(t,e,!1),e>=t.length)throw new y("YAML: unexpected end of the stream within a flow collection");if(t[e]==="}")return[a,e+1];F(t[e],o);let u;[u,e]=b(t,e,":,}",i+1),e=_(t,e,!1);let f=null;t[e]===":"&&([f,e]=b(t,e+1,",}",i+1)),I(a,String(u),f),e=_(t,e,!1),o=t[e]===",",o&&e++}}if(n==="["){let a=[];e++;let o=!0;for(;;){if(e=_(t,e,!1),e>=t.length)throw new y("YAML: unexpected end of the stream within a flow collection");if(t[e]==="]")return[a,e+1];F(t[e],o);let u;[u,e]=b(t,e,",]",i+1),a.push(u),e=_(t,e,!1),o=t[e]===",",o&&e++}}if(n==='"'){let a=e+1;for(;a<t.length&&t[a]!=='"';)a+=t[a]==="\\"?2:1;if(a>=t.length)throw new y("YAML: unexpected end of the stream within a double quoted scalar");return[vt(t.slice(e+1,a)),a+1]}if(n==="'"){let a=e+1;for(;a<t.length;){if(t[a]==="'"){if(t[a+1]!=="'")break;a++}a++}if(a>=t.length)throw new y("YAML: unexpected end of the stream within a single quoted scalar");return[A(t.slice(e+1,a)).replace(/''/g,"'"),a+1]}let l=e;for(;l<t.length;){let a=t[l];if(r.includes(a)&&(a!==":"||l+1>=t.length||/[\s,[\]{}]/.test(t[l+1])))break;if(a==="#"&&l>e&&/\s/.test(t[l-1])){let o=t.indexOf(`
`,l);return[z(A(t.slice(e,l).trim())),o===-1?t.length:o]}l++}return[z(A(t.slice(e,l).trim())),l]}function O(t){let e="";for(let r=0;r<t.length;r++){let i=t[r];if(e)i==="\\"&&e==='"'?r++:i===e&&(e="");else if(i==='"'||i==="'")e=i;else if(i==="#"&&(r===0||t[r-1]===" "||t[r-1]==="	"))return t.slice(0,r)}return t}function yt(t,e,r){let i=e[0]===">",n=e.includes("-")?"-":e.includes("+")?"+":"",l=/[1-9]/.exec(e),a=l?r+Number(l[0]):-1,o=[];for(;t.i<t.lines.length;){let s=t.lines[t.i];if(s.trim()===""){o.push(""),t.i++;continue}let c=s.length-s.trimStart().length;if(a===-1){if(c<=r)break;a=c}if(c<a)break;o.push(s.slice(a)),t.i++}let u=0;for(;o.length>0&&o[o.length-1]==="";)o.pop(),u++;let f;if(i){f="";for(let s=0;s<o.length;s++){let c=o[s];if(s>0){let d=o[s-1];c===""?f+=`
`:d!==""&&(f+=/^[ \t]/.test(d)||/^[ \t]/.test(c)?`
`:" ")}f+=c}}else f=o.join(`
`);return o.length===0?n==="+"?`
`.repeat(u):"":n==="-"?f:n==="+"?f+`
`.repeat(u+1):f+`
`}function M(t,e,r){let i=e[0];if((i==="|"||i===">")&&/^[|>][-+0-9]*\s*(?:#.*)?$/.test(e))return yt(t,e,r);if(i==="{"||i==="["||i==='"'||i==="'"){let l=t.i,a=e,o=0,u=1;for(;;)try{let[f,s]=b(a,0,""),c=0;for(let h=a.indexOf(`
`);h!==-1&&h<s;h=a.indexOf(`
`,h+1))c++;let d=a.indexOf(`
`,s);if(O(a.slice(s,d===-1?a.length:d)).trim()!=="")throw new Error("YAML: unexpected content after a value");return t.i=l+c,f}catch(f){if(!(f instanceof y))throw f;if(l+o>=t.lines.length)throw new Error(f.message);let s=t.lines.slice(l+o,l+o+u);a+=`
`+s.join(`
`),o+=s.length,u*=2}}let n=O(e).trim();for(;t.i<t.lines.length;){let l=t.lines[t.i];if(l.trim()===""){let o=t.i;for(;o<t.lines.length&&t.lines[o].trim()==="";)o++;if(o>=t.lines.length||t.lines[o].length-t.lines[o].trimStart().length<=r)break;n+=`
`.repeat(o-t.i),t.i=o;continue}if(l.length-l.trimStart().length<=r)break;let a=O(l).trim();n+=(n.endsWith(`
`)?"":" ")+a,t.i++}return z(n)}function $(t,e,r=0){if(r>et)throw new Error("YAML: nesting is too deep");if(t.skipBlank(),t.i>=t.lines.length)return null;let i=t.indent();if(i<e)return null;let n=t.lines[t.i].slice(i);if(n==="-"||n.startsWith("- ")){let a=[];for(;t.i<t.lines.length&&(t.skipBlank(),!(t.i>=t.lines.length||t.indent()!==i));){let o=t.lines[t.i].slice(i);if(o!=="-"&&!o.startsWith("- "))break;let u=o.slice(1),f=u.length-u.trimStart().length+1,s=O(u).trim();s===""?(t.i++,a.push($(t,i+1,r+1))):V(s)!==null?(t.lines[t.i]=" ".repeat(i+f)+u.trimStart(),a.push($(t,i+f,r+1))):(t.i++,a.push(M(t,u.trim(),i)))}return a}if(V(n)===null)return t.i++,M(t,n.trim(),i-1);let l={};for(;t.i<t.lines.length&&(t.skipBlank(),!(t.i>=t.lines.length));){let a=t.indent();if(a<i)break;if(a>i)throw new Error("YAML: bad indentation of a mapping entry");let o=t.lines[t.i].slice(i),u=V(o);if(!u)throw new Error("YAML: can not read a block mapping entry");let f=String(b(u.key,0,"")[0]),s=o.slice(u.length);if(t.i++,O(s).trim()==="")if(t.skipBlank(),t.i<t.lines.length){let c=t.indent(),d=t.lines[t.i].slice(c),h=d==="-"||d.startsWith("- ");I(l,f,c>i||h&&c===i?$(t,h?i:i+1,r+1):null)}else I(l,f,null);else I(l,f,M(t,s.trim(),i))}return l}function bt(t){let e=t.trim();if(e[0]==="{"||e[0]==="[")try{let[n,l]=b(e,0,"");if(_(e,l,!1)===e.length)return n}catch(n){throw n instanceof y?new Error(n.message):n}let r=new gt(t),i=$(r,0);if(r.skipBlank(),r.i<r.lines.length&&r.lines[r.i].trim()!=="...")throw new Error("YAML: end of the stream or a document separator is expected");return i}function Et(t){return t<128?t===32||t>=9&&t<=13:t===160||t===5760||t>=8192&&t<=8202||t===8232||t===8233||t===8239||t===8287||t===12288||t===65279}function xe(t){return t===32||t===9}function Ae(t){return t===10||t===13||t===8232||t===8233}function Oe(t){return t>=48&&t<=57}function qe(t){return t>=65&&t<=90||t>=97&&t<=122}function Te(t){return t>=48&&t<=57||t>=65&&t<=70||t>=97&&t<=102}function Le(t){return t>=48&&t<=57||t>=65&&t<=90||t>=97&&t<=122||t===95}var p=class extends Error{code;type;mermaidType;line;column;snippet;constructor(t,e="syntax",r={}){super(t),this.name="PeleError",this.code=e,this.type=r.type??null,this.mermaidType=r.mermaidType??null,this.line=r.line??0,this.column=r.column??0,this.snippet=r.snippet??""}};function kt(t,e,r){return Array.from(t.matchAll(e),i=>[i.index,i.index+i[0].length,r])}function xt(t,e){let r=0;for(let[i,n,l]of t){let a=i-r;if(e<a)break;if(e<a+l)return i+Math.min(e-a,n-i-1);r+=n-i-l}return e+r}function At(t,e){for(let r=t.length-1;r>=0;r--)e=xt(t[r],e);return e}var E;function Ot(t,e){let r=E;E=t;try{return e()}finally{E=r}}function G(t,e){return E!==void 0&&t===E.parsed?E.find(e):[t,e]}function qt(t,e){let r=t.trimEnd().length;r>0&&e>=r?([t,e]=G(t,r-1),e++):[t,e]=G(t,e);let i=1,n=0;for(let u=t.indexOf(`
`);u!==-1&&u<e;u=t.indexOf(`
`,u+1))i++,n=u+1;let l=t.indexOf(`
`,e);l===-1&&(l=t.length);let a=e-n+1,o=t.slice(n,l);return{line:i,column:a,snippet:o+`
`+"-".repeat(a-1)+"^"}}function De(t,e,r,i,n=!1){let l=qt(e,r),a=n?`Lexical error on line ${l.line}. Unrecognized text.`:`Parse error on line ${l.line}:`,o=n?`${a}
${l.snippet}`:`${a}
${l.snippet}
${i}`;return new p(o,"syntax",{type:t,...l})}var Tt="amp:38,lt:60,gt:62,quot:34,apos:39,nbsp:160,shy:173,iexcl:161,cent:162,pound:163,curren:164,yen:165,sect:167,copy:169,laquo:171,not:172,reg:174,deg:176,plusmn:177,sup2:178,sup3:179,micro:181,para:182,middot:183,sup1:185,raquo:187,frac14:188,frac12:189,frac34:190,iquest:191,times:215,divide:247,ndash:8211,mdash:8212,lsquo:8216,rsquo:8217,sbquo:8218,ldquo:8220,rdquo:8221,bdquo:8222,dagger:8224,Dagger:8225,bull:8226,hellip:8230,permil:8240,prime:8242,Prime:8243,lsaquo:8249,rsaquo:8250,euro:8364,trade:8482,larr:8592,uarr:8593,rarr:8594,darr:8595,harr:8596,lArr:8656,uArr:8657,rArr:8658,dArr:8659,hArr:8660,forall:8704,part:8706,exist:8707,empty:8709,nabla:8711,isin:8712,notin:8713,ni:8715,prod:8719,sum:8721,minus:8722,radic:8730,infin:8734,and:8743,or:8744,cap:8745,cup:8746,int:8747,there4:8756,sim:8764,cong:8773,asymp:8776,ne:8800,equiv:8801,le:8804,ge:8805,sub:8834,sup:8835,sube:8838,supe:8839,oplus:8853,otimes:8855,perp:8869,sdot:8901,loz:9674,spades:9824,clubs:9827,hearts:9829,diams:9830,check:10003,cross:10007,AMP:38,LT:60,GT:62,QUOT:34,lsqb:91,rsqb:93,lcub:123,rcub:125,verbar:124,VerticalLine:124,midast:42,DiacriticalGrave:96,Hat:94,UnderBar:95,equals:61,colon:58,semi:59,num:35,percnt:37,lpar:40,rpar:41,lbrack:91,rbrack:93,lbrace:123,rbrace:125,vert:124,sol:47,bsol:92,quest:63,excl:33,ast:42,plus:43,comma:44,period:46,dollar:36,commat:64,grave:96,hat:94,lowbar:95,tilde:126,Alpha:913,Beta:914,Gamma:915,Delta:916,Epsilon:917,Zeta:918,Eta:919,Theta:920,Iota:921,Kappa:922,Lambda:923,Mu:924,Nu:925,Xi:926,Omicron:927,Pi:928,Rho:929,Sigma:931,Tau:932,Upsilon:933,Phi:934,Chi:935,Psi:936,Omega:937,alpha:945,beta:946,gamma:947,delta:948,epsilon:949,zeta:950,eta:951,theta:952,iota:953,kappa:954,lambda:955,mu:956,nu:957,xi:958,omicron:959,pi:960,rho:961,sigmaf:962,sigma:963,tau:964,upsilon:965,phi:966,chi:967,psi:968,omega:969",D;function Lt(t){if(!D){D=new Map;for(let e of Tt.split(",")){let r=e.indexOf(":");D.set(e.slice(0,r),String.fromCodePoint(Number(e.slice(r+1))))}}return D.get(t)}function W(t,e){return t>0&&t<=1114111&&(t<55296||t>57343)?String.fromCodePoint(t):e}var Dt=/&(?:#(\d+)|#[xX]([0-9a-fA-F]+)|(\w+));/g,U="ﬂ°",rt="¶ß";function Pt(t){let e="",r=0,i=t.indexOf(U);for(;i!==-1;){let n=t.indexOf("¶",i+2);if(n===-1)break;if(t[n+1]==="ß"){let l=t[i+2]==="°";e+=t.slice(r,i)+(l?"&#":"&")+t.slice(i+(l?3:2),n)+";",r=n+2}i=t.indexOf(U,n+1)}return r===0?t:e+t.slice(r)}var It=/ﬂ°°?(\w+)¶ß/g;function X(t){return t.includes(rt)?t.replace(It,"#$1;"):t}function Z(t){return t.includes(rt)&&(t=Pt(t)),t.includes("&")&&(t=t.replace(Dt,(e,r,i,n)=>r?W(Number(r),e):i?W(parseInt(i,16),e):Lt(n)??e)),t}var q,T=new Map;function $t(t,e){let r=q,i=T;q=t,T=new Map;try{return e()}finally{q=r,T=i}}function Pe(t){if(q===void 0)return"";let e=T.get(t);return e===void 0&&(e=q(t)??"",T.set(t,e)),e}var m,k=new Map;function Rt(t,e){let r=m,i=k;m=t,k=new Map;try{return e()}finally{m=r,k=i}}function Ie(){return m!==void 0}function H(t){return Number.isFinite(t)&&t>0}function $e(t,e){if(m===void 0)return;let r=e+`
`+t;if(k.has(r))return k.get(r);let i=m(t,e)??void 0,n=i&&H(i.width)&&H(i.height)&&typeof("svg"in i?i.svg:i.html)=="string"?i:void 0;return k.set(r,n),n}function Re(t){if(m===void 0)return t();let e=m;m=void 0;try{return t()}finally{m=e}}var Vt="7q7q9vfgfgopij5b9999atg87q997q7qfgfgfgfgfgfgfgfgfgfg7q7qg8g8g8fgs7ijijk2k2ijgzlmk27qdwijfgn5k2lmijlmk2ijgzk2ijq8ijijgz7q7q7qd1fg99fgfgdwfgfg7qfgfg6666dw66n5fgfgfgfg99dw7qfgdwk2dwdwdw9a789ag8",Mt="7q99d6fgfgopk26m9999atg87q997q7qfgfgfgfgfgfgfgfgfgfg9999g8g8g8gzr3k2k2k2k2ijgzlmk27qfgk2gzn5k2lmijlmk2ijgzk2ijq8ijijgz997q99g8fg99fggzfggzfg99gzgz7q7qfg7qopgzgzgzgzatfg99gzfglmfgfgdwat7satg8",it=1.2;function J(t){let e=new Uint16Array(95);for(let r=0;r<95;r++)e[r]=parseInt(t.substr(r*2,2),36);return e}var Ct,jt;function St(t){return t>=4352&&t<=4447||t>=11904&&t<=42191||t>=44032&&t<=55203||t>=63744&&t<=64255||t>=65072&&t<=65103||t>=65280&&t<=65376||t>=65504&&t<=65510||t>=55296&&t<=56319}function zt(t){return t===173||t>=768&&t<=879||t>=8203&&t<=8207||t>=56320&&t<=57343||t>=65024&&t<=65039||t===65279}var Nt={width(t,e,r){let i=(r&4)!==0,n=r&24?e/it:e,l=r&1?jt??=J(Mt):Ct??=J(Vt),a=0;for(let o=0;o<t.length;o++){let u=t.charCodeAt(o);if(!(u<32))if(u<127)a+=i?600:l[u-32];else{if(zt(u))continue;St(u)?a+=i?1200:1e3:a+=i?600:580}}return a*n/1e3}};function Yt(){let t=globalThis;try{if(t.OffscreenCanvas)return new t.OffscreenCanvas(1,1).getContext("2d");if(t.document)return t.document.createElement("canvas").getContext("2d")}catch{return null}return null}var Bt=2e4;function K(){let t=globalThis;return t.document?.fonts??t.fonts}function Ft(t,e,r){try{return t?.check(e,r)??!0}catch{return!0}}function Gt(t,e="monospace"){let r=Yt();if(!r)return null;let i=new Map,n="",l=K()?.size;return{width(a,o,u){let f=K();f?.size!==l&&(l=f?.size,i.clear());let s=u&24?o/it:o,c=(u&2?"italic ":"")+(u&1?"bold ":"")+s+"px "+(u&4?e:t),d=i.get(c);d||i.set(c,d=new Map);let h=d.get(a);return h===void 0&&(c!==n&&(r.font=n=c),h=r.measureText(a).width,Ft(f,c,a)&&(d.size>=Bt&&d.clear(),d.set(a,h))),h}}}var Q=new Map;function Ve(t="sans-serif",e="monospace"){let r=t+`
`+e,i=Q.get(r);return i||(i=Gt(t,e)??Nt,Q.set(r,i)),i}var Wt=[["flowchart","flowchart-elk",/^\s*flowchart-elk/],["mindmap","mindmap",/^\s*mindmap/],["architecture","architecture",/^\s*architecture/],["agentflow","agentflow",/^\s*agentflow-beta\b/],["c4","c4",/^\s*(?:C4Context|C4Container|C4Component|C4Dynamic|C4Deployment)/],["kanban","kanban",/^\s*kanban/],["class","classDiagram",/^\s*classDiagram/],["er","er",/^\s*erDiagram/],["gantt","gantt",/^\s*gantt/],["info","info",/^\s*info/],["pie","pie",/^\s*pie/],["requirement","requirement",/^\s*requirement(Diagram)?/],["sequence","sequence",/^\s*sequenceDiagram/],["swimlane","swimlane",/^\s*swimlane-beta\b/],["flowchart","flowchart-v2",/^\s*(graph|flowchart)/],["timeline","timeline",/^\s*timeline/],["gitGraph","gitGraph",/^\s*gitGraph/],["state","stateDiagram",/^\s*stateDiagram/],["journey","journey",/^\s*journey/],["quadrantChart","quadrantChart",/^\s*quadrantChart/],["sankey","sankey",/^\s*sankey(-beta)?/],["packet","packet",/^\s*packet(-beta)?/],["xychart","xychart",/^\s*xychart(-beta)?/],["block","block",/^\s*block(-beta)?/],["eventmodeling","eventmodeling",/^\s*eventmodeling/],["treeView","treeView",/^\s*treeView-beta/],["radar","radar",/^\s*radar-beta/],["ishikawa","ishikawa",/^\s*ishikawa(-beta)?\b/i],["treemap","treemap",/^\s*treemap/],["railroad","railroad",/^\s*railroad-beta/i],["railroad","railroadEbnf",/^\s*railroad-ebnf-beta/i],["railroad","railroadAbnf",/^\s*railroad-abnf-beta/i],["railroad","railroadPeg",/^\s*railroad-peg-beta/i],["venn","venn",/^\s*venn-beta/],["wardley","wardley",/^\s*wardley-beta/i],["cynefin","cynefin",/^\s*cynefin-beta(?:[\s:]|$)/],["usecase","usecase",/^\s*usecase-beta(?:\s|$)/]];function nt(t){for(let[e,r,i]of Wt)if(i.test(t))return{type:e,mermaidType:r};return null}var Ut=/^\s*%%(?!{)[^\n]+\n?/gm,v=/%{2}{\s*(?:(\w+)\s*:|(\w+))\s*(?:(\w+)|((?:(?!}%{2}).|\r?\n)*))?\s*(?:}%{2})?/gi,Xt=/<(\w+)([^>]*)>/g,Zt=/="([^"]*)"/g,Ht=new Set(["__proto__","constructor","prototype"]);function at(t,e,r){return r?.push(kt(t,e,0)),t.replace(e,"")}function lt(t,e){t.includes("%%")&&(t=at(t,Ut,e));let r=t.trimStart();return e?.push([[0,t.length-r.length,0]]),r}function ot(t){return t.includes("\r")?t.replace(/\r\n?/g,`
`):t}function P(t){return t===`
`||t==="\r"}function C(t){return t!==void 0&&/\s/.test(t)}function Jt(t){let e=0;for(;e<t.length&&C(t[e])&&!P(t[e]);)e++;let r=t.slice(0,e);if(!t.startsWith("---",e))return;let i=[];for(let c=e+3;c<t.length&&C(t[c]);c++)P(t[c])&&i.push(c);if(i.length===0)return;let n=r+"---",l=c=>{if(!P(t[c])||!t.startsWith(n,c+1))return-1;let d=-1;for(let h=c+1+n.length;h<t.length&&C(t[h]);h++)P(t[h])&&(d=h);return d},a=`
`+n,o=-1;for(let c=t.lastIndexOf(a);c>i[0];c=t.lastIndexOf(a,c-1))if(l(c)!==-1){o=c;break}if(o===-1)return;let u=i[0];for(let c of i)c<o&&(u=c);let f=u+1,s=f>0?f-1:0;for(let c=t.indexOf(a,s);c!==-1&&c<=o;c=t.indexOf(a,c+1)){if(c<f)continue;let d=l(c);if(d!==-1)return{indent:r,body:t.slice(f,c),length:d+1}}}function w(t){return typeof t=="object"&&t!==null&&!Array.isArray(t)}function R(t,e){for(let r of Object.keys(e)){if(Ht.has(r))continue;let i=e[r],n=t[r];w(i)&&w(n)?R(n,i):w(i)?t[r]=R({},i):t[r]=i}return t}function Kt(t,e,r){if(!t.includes("%%{"))return t;let i=t.trim().replace(/'/g,'"');v.lastIndex=0;let n;for(;(n=v.exec(i))!==null;){n.index===v.lastIndex&&v.lastIndex++;let l=n[1]??n[2];if(l==="wrap")e.wrap=!0;else if((l==="init"||l==="initialize")&&n[4])try{let a=JSON.parse(n[4].trim());w(a)&&R(e,a)}catch{}}return v.lastIndex=0,at(t,v,r)}function N(t,e){let r=ot(t),i=r.includes("<")?r.lastIndexOf(">"):-1;i>0&&(r=r.slice(0,i+1).replace(Xt,(u,f,s)=>"<"+f+s.replace(Zt,"='$1'")+">")+r.slice(i+1));let n={},l,a=0,o=r.includes("---")?Jt(r):void 0;if(o){let u=o.indent?o.body.split(`
`).map(s=>s.startsWith(o.indent)?s.slice(o.indent.length):s).join(`
`):o.body,f;try{f=bt(u)}catch(s){throw new p(`Front matter is not valid YAML. ${s.message}`,"syntax")}if(w(f)&&(f.title&&(l=String(f.title)),w(f.config)&&R(n,f.config),f.displayMode)){let s=w(n.gantt)?n.gantt:n.gantt={};s.displayMode=String(f.displayMode)}for(let s=r.indexOf(`
`);s!==-1&&s<o.length;s=r.indexOf(`
`,s+1))a++;r=r.slice(o.length),e?.push([[0,o.length,0]])}return r=Kt(r,n,e),{text:lt(r),title:l,config:n,withComments:r,lineOffset:a}}var Qt=/#\w+;/g,te=/^\+?\d+$/,j=new RegExp("[\\n\\r\u2028\u2029]","g");function st(t){if(t===void 0)return;let e=[];return t.push(e),e}function tt(t,e,r){let i=st(r),n=t.indexOf(e);if(n===-1)return t;let l="",a=0;for(;n!==-1;){j.lastIndex=n;let o=j.test(t)?j.lastIndex-1:t.length,u=!1,f=-1;for(let s=n+e.length;s<o;s++){let c=t.charCodeAt(s);if(c===58)u=!0;else if(c===35){if(u){f=s;break}}else Et(c)&&(u=!1)}if(f!==-1){let s=t.lastIndexOf(";",o-1);s>f&&(i?.push([s,s+1,0]),l+=t.slice(a,s),a=s+1)}n=o>=t.length?-1:t.indexOf(e,o+1)}return a===0?t:l+t.slice(a)}function ut(t,e){if(!t.includes("#"))return t;t=tt(tt(t,"style",e),"classDef",e);let r=st(e);return t.replace(Qt,(i,n)=>{let l=i.substring(1,i.length-1),a=(te.test(l)?"ﬂ°°":"ﬂ°")+l+"¶ß";return r?.push([n,n+i.length,a.length]),a})}Math.random().toString(36).slice(2,7);var Y=new Map;function ee(...t){for(let e of t)Y.set(e.type,e)}function re(t){return Y.has(t)}var ie=5e4,ne=4e6,ae=5e3;function le(t){try{return t()}catch(e){throw e instanceof RangeError?new p("Diagram is nested too deeply.","limit"):e}}function ft(t,e){try{return e()}catch(r){if(r instanceof RangeError)throw new p("Diagram is nested too deeply.","limit",t);if(r instanceof p){r.type??=t.type,r.mermaidType??=t.mermaidType;let i=X(r.message);i!==r.message&&(r.stack=r.stack?.replace(r.message,()=>i),r.message=i),r.snippet=X(r.snippet)}throw r}}var oe=new WeakMap;function se(t,e=ie,r=ae,i){if(t.length>e)throw new p(`Diagram source is longer than the limit of ${e} characters.`,"limit");let n=N(t),l=nt(n.text);if(l===null)throw new p("No diagram type detected for the given text.","unsupported-diagram");let a=Y.get(l.type);if(a===void 0)throw new p(`Diagram type "${l.type}" is not supported yet.`,"unsupported-diagram",l);let o=i?{...i,...n.config}:n.config,u=a.keepComments===!0,f=ut(u?n.withComments:n.text)+`
`,s=ft(l,()=>Ot({parsed:f,find:ue(t,u)},()=>a.parse(f,o,n.title,n.lineOffset,{maxEdges:r})));return{...l,diagram:a,model:s,config:o}}function ue(t,e){let r,i="";return n=>{if(r===void 0){r=[];let l=N(t,r);ut(e?l.withComments:lt(l.withComments,r),r),i=ot(t)+`
`}return[i,At(r,n)]}}function fe(t,e){if(typeof t=="string")return se(t,e.limit,e.maxEdges,e.config);let r=oe.get(t);if(r===void 0)throw new TypeError("render() takes diagram text or a model that parse() returned.");return r}function ce(t){return nt(N(t).text)?.type??null}function ge(t,e={}){return le(()=>{let{type:r,mermaidType:i,diagram:n,model:l,config:a}=fe(t,e),o=a[n.section??r],u=typeof o=="object"&&o!==null&&!Array.isArray(o)&&o.useMaxWidth===!1,f=e.responsive??!u,s=e.icons,c=s&&(L=>s(Z(L))),d=ft({type:r,mermaidType:i},()=>Rt(n.math?e.math:void 0,()=>$t(c,()=>n.render(l,a,{...e,responsive:f,icons:c})))),h=e.outputLimit??ne;if(d.svg.length>h)throw new p(`Diagram output is longer than the limit of ${h} characters.`,"limit",{type:r,mermaidType:i});for(let L of d.links)L.id=Z(L.id);return{type:r,mermaidType:i,...d}})}var de=new Map([["flowchart",()=>g(()=>import("./chunk-LTYQZ5U5-DFMDZLH7.js").then(t=>t.L),__vite__mapDeps([0,1,2,3,4,5,6,7,8,9,10,11])).then(t=>t.flowchart)],["pie",()=>g(()=>import("./chunk-ZZDR4CN3-CtZldqVh.js"),__vite__mapDeps([12,11,13,4,14,15,16])).then(t=>t.pie)],["er",()=>g(()=>import("./chunk-S6DWMCK5-C3ce0AyS.js"),__vite__mapDeps([17,18,3,4,5,6,7,8,9,11,14,15,16])).then(t=>t.er)],["mindmap",()=>g(()=>import("./chunk-6DDU7VKX-DOaSOsWT.js"),__vite__mapDeps([19,20,4,8,10,11,14,15,16])).then(t=>t.mindmap)],["kanban",()=>g(()=>import("./chunk-ZFRCZTLK-BmJSzXt6.js"),__vite__mapDeps([21,20,4,8,9,11,14,15,16])).then(t=>t.kanban)],["timeline",()=>g(()=>import("./chunk-CUSPXG5M-DW_bcJmZ.js"),__vite__mapDeps([22,23,24,4,11,6,7,14,15,16])).then(t=>t.timeline)],["journey",()=>g(()=>import("./chunk-45MVAN6X-uZkQo6o_.js"),__vite__mapDeps([25,23,24,4,11,14,15,16])).then(t=>t.journey)],["class",()=>g(()=>import("./chunk-NMN3IKWL-D18FBsN9.js"),__vite__mapDeps([26,18,2,3,4,5,6,7,8,9,10,11,14,15,16])).then(t=>t.classDiagram)],["quadrantChart",()=>g(()=>import("./chunk-JRCWTJEL-DdvRJzVp.js"),__vite__mapDeps([27,28,11,4,14,15,16])).then(t=>t.quadrantChart)],["xychart",()=>g(()=>import("./chunk-WXKV2YEK-CTMNogee.js"),__vite__mapDeps([29,28,11,4,14,15,16])).then(t=>t.xychart)],["state",()=>g(()=>import("./chunk-EOJSJZXM-C79EuHKj.js"),__vite__mapDeps([30,5,6,7,4,8,9,10,11,14,15,16])).then(t=>t.state)],["gantt",()=>g(()=>import("./chunk-L74FQTH5-0-0Q_N06.js"),__vite__mapDeps([31,9,4,11,14,15,16])).then(t=>t.gantt)],["architecture",()=>g(()=>import("./chunk-G2OEIG6X-C02V7txK.js"),__vite__mapDeps([32,11,13,6,7,4,14,15,16])).then(t=>t.architecture)],["requirement",()=>g(()=>import("./chunk-STIOTUT7-o7sRRYV4.js"),__vite__mapDeps([33,5,6,7,4,8,11,14,15,16])).then(t=>t.requirement)],["sankey",()=>g(()=>import("./chunk-LFFXNLRS-DsJntrWE.js"),__vite__mapDeps([34,11,4,14,15,16])).then(t=>t.sankey)],["packet",()=>g(()=>import("./chunk-YNX532HU-ChVUJVkP.js"),__vite__mapDeps([35,36,37,4,11,13,14,15,16])).then(t=>t.packet)],["radar",()=>g(()=>import("./chunk-WM7NR6YK-B8pMbyrQ.js"),__vite__mapDeps([38,11,13,4,14,15,16])).then(t=>t.radar)],["treemap",()=>g(()=>import("./chunk-D3L7O4X2-DI5envg5.js"),__vite__mapDeps([39,36,11,13,7,4,14,15,16])).then(t=>t.treemap)],["info",()=>g(()=>import("./chunk-OU2GIT2H-D4gmKOMU.js"),__vite__mapDeps([40,13,4,14,15,16])).then(t=>t.info)],["sequence",()=>g(()=>import("./chunk-CLQLV5VT-BT9CBb7F.js"),__vite__mapDeps([41,37,4,8,11,6,7,14,15,16])).then(t=>t.sequence)],["gitGraph",()=>g(()=>import("./chunk-EGADTWYV-CopLFi05.js"),__vite__mapDeps([42,24,4,11,13,14,15,16])).then(t=>t.gitGraph)],["c4",()=>g(()=>import("./chunk-LBIZYCRR-CylyV9Hc.js"),__vite__mapDeps([43,37,4,9,10,11,6,7,14,15,16])).then(t=>t.c4)],["block",()=>g(()=>import("./chunk-LAV4ZXOS-D5aiPh-A.js"),__vite__mapDeps([44,8,4,10,11,6,7,14,15,16])).then(t=>t.block)],["railroad",()=>g(()=>import("./chunk-J5J2NR2G-DHdwzCTW.js"),__vite__mapDeps([45,11,13,4,14,15,16])).then(t=>t.railroad)],["agentflow",()=>g(()=>import("./chunk-63WH7YNF-OGGOKfKx.js"),__vite__mapDeps([46,1,2,3,4,5,6,7,9,10,11,14,15,16])).then(t=>t.agentflow)],["treeView",()=>g(()=>import("./chunk-43YPWK3Q-2XYOPoq_.js"),__vite__mapDeps([47,48,13,37,4,11,14,15,16])).then(t=>t.treeView)],["cynefin",()=>g(()=>import("./chunk-PJ7X32S5-B0AkdpMT.js"),__vite__mapDeps([49,13,6,7,4,14,15,16])).then(t=>t.cynefin)],["wardley",()=>g(()=>import("./chunk-GXJ2T77W-Uneegcy9.js"),__vite__mapDeps([50,48,13,11,6,7,4,14,15,16])).then(t=>t.wardley)],["eventmodeling",()=>g(()=>import("./chunk-RLLQ44NJ-7iTB7WxG.js"),__vite__mapDeps([51,48,13,37,4,11,6,7,14,15,16])).then(t=>t.eventmodeling)],["usecase",()=>g(()=>import("./chunk-NMUA3R2D-oPdtXpTE.js"),__vite__mapDeps([52,3,4,5,6,7,8,11,14,15,16])).then(t=>t.usecase)],["venn",()=>g(()=>import("./chunk-NY5A6PPW-i0s6XO6C.js"),__vite__mapDeps([53,7,4,14,15,16])).then(t=>t.venn)],["ishikawa",()=>g(()=>import("./chunk-HX3UMAK7-DvCjimDD.js"),__vite__mapDeps([54,37,4,11,6,7,14,15,16])).then(t=>t.ishikawa)],["swimlane",()=>g(()=>import("./chunk-46GJKBLZ-C6PjSHyw.js"),__vite__mapDeps([55,0,1,2,3,4,5,6,7,8,9,10,11,14,15,16])).then(t=>t.swimlane)]]),S=new Map;function he(t){if(t===null)return Promise.resolve(!1);if(re(t))return Promise.resolve(!0);let e=S.get(t);if(e===void 0){let r=de.get(t);if(r===void 0)return Promise.resolve(!1);e=r().then(i=>(ee(i),!0),i=>{throw S.delete(t),i}),S.set(t,e)}return e}async function me(t,e={}){let r=null;try{r=ce(t)}catch{}return await he(r),ge(t,e)}let pe=0;const _e=new Set(["fill","fill-opacity","stroke","stroke-width","stroke-opacity","stroke-dasharray","stroke-linecap","stroke-linejoin","font-size","font-weight","font-style","text-anchor","opacity","rx","ry"]);function we(t){const e=r=>r.replaceAll("&","&amp;").replaceAll('"',"&quot;").replaceAll("<","&lt;").replaceAll(">","&gt;");return t.replace(/<[^>]+>/g,r=>r.replace(/\sstyle\s*=\s*(?:"([^"]*)"|'([^']*)')/gi,(i,n,l)=>{const a=[];for(const o of(n??l??"").split(";")){const u=o.indexOf(":"),f=o.slice(0,u).trim();_e.has(f)&&a.push(` ${f}="${e(o.slice(u+1).trim())}"`)}return a.join("")}))}async function ve(t,e){const r=await me(e,{links:!1,images:!1,idPrefix:`commander-diagram-${++pe}-`,limit:2e4,maxEdges:200,outputLimit:1e6}),i=ct.sanitize(we(r.svg),{USE_PROFILES:{svg:!0,svgFilters:!0},RETURN_DOM_FRAGMENT:!0,FORBID_ATTR:["style"],FORBID_TAGS:["script","foreignObject","style","a","image","use","animate","animateTransform","set"]}),n=i.querySelector("svg");if(!n)throw new Error("Diagram has no SVG");for(const a of i.querySelectorAll("*"))for(const o of[...a.attributes])(/href$/i.test(o.name)&&!o.value.startsWith("#")||/url\(/i.test(o.value)&&!/^url\(\s*(['"]?)#[\w:.-]+\1\s*\)$/i.test(o.value)||/@import/i.test(o.value))&&a.removeAttribute(o.name);const l=t.createElement("figure");return l.className="rich-diagram",n.setAttribute("role","img"),n.setAttribute("aria-label","Mermaid diagram"),l.append(t.importNode(n,!0)),l}const Me=Object.freeze(Object.defineProperty({__proto__:null,diagram:ve},Symbol.toStringTag,{value:"Module"}));export{X as J,At as K,qt as R,De as V,kt as Z,Et as a,bt as b,Re as c,Ve as d,Z as e,$e as f,xe as g,Me as h,Le as i,Ae as o,p as q,Pe as r,Ie as s,Oe as t,qe as u,G as w,Te as x};

/*! Pele and DOMPurify notices
MIT License

Copyright (c) 2026 kepano

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

---

The reset icon of the zoom controls is "rotate-ccw" from Lucide v1.14.0
(https://lucide.dev), under the ISC License:

Copyright (c) 2026 Lucide Icons and Contributors

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.
*/
/*! @license DOMPurify 3.4.17 | (c) Cure53 and other contributors | Released under the Apache license 2.0 and Mozilla Public License 2.0 | github.com/cure53/DOMPurify/blob/3.4.17/LICENSE */
