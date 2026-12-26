// 沒選過配色的人，跟著系統的深淺色。放在畫面出現之前，才不會先閃一下白的。
const page = document.documentElement;
page.dataset.theme ||= matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
