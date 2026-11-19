// /*!
//  * Escale, widget de réservation directe.
//  *
//  * À coller sur votre site, là où le widget doit apparaître :
//  *
//  *   <div data-escale-widget="votre-logement"><a href="https://escale.voyage/logement/votre-logement">Réserver en direct</a></div>
//  *   <script src="https://escale.voyage/widget.js" data-logement="votre-logement" async></script>
//  *
//  * Le script remplace le contenu du bloc (ou, sans bloc, s'insère juste après
//  * lui) par un cadre qui affiche votre calendrier, vos prix et la réservation.
//  * Le cadre prend la hauteur de son contenu : pas de barre de défilement. Si
//  * le script ne tourne pas (site qui retire les scripts, politique de
//  * sécurité stricte), le lien du bloc reste : le visiteur peut réserver.
//  *
//  * Options sur la balise script :
//  *   data-logement  l'adresse de votre page (obligatoire)
//  *   data-couleur   couleur d'accent, ex. "#0A7D6E" (sinon celle des réglages)
//  *   data-cible     sélecteur CSS du bloc où l'afficher (sinon le bloc
//  *                  data-escale-widget du même logement)
//  *   data-lang      langue du voyageur : fr, en, de ou nl (sinon la langue
//  *                  de votre page, <html lang>, si c'est l'une des quatre ;
//  *                  sinon celle du navigateur du visiteur)
//  *
//  * Aucun cookie, aucun suivi : le script ne fait que poser le cadre.
//  */
(function () {
  "use strict";
  var ORIGINE = (function () {
    try {
      var s = document.currentScript && document.currentScript.src;
      return s ? new URL(s).origin : "https://escale.voyage";
    } catch (e) {
      return "https://escale.voyage";
    }
  })();
  var SLUG = /^[a-z0-9-]{1,80}$/;
  var COULEUR = /^#?[0-9a-fA-F]{6}$/;
  var LANGUES = /^(fr|en|de|nl)$/;
  // Titre du cadre (accessibilité), repris de widget.titreCadre dans
  // src/lib/i18n-voyageur.ts.
  var TITRES = { fr: "Réserver en direct", en: "Book direct", de: "Direkt buchen", nl: "Rechtstreeks boeken" };
  var cadres = [];

  function poser(script) {
    if (script.getAttribute("data-escale-pose")) return;
    script.setAttribute("data-escale-pose", "1");
    var slug = (script.getAttribute("data-logement") || "").trim().toLowerCase();
    if (!SLUG.test(slug)) {
      if (window.console) console.warn("[Escale] data-logement manquant ou invalide sur la balise du widget.");
      return;
    }
    var couleur = (script.getAttribute("data-couleur") || "").trim();
    // Langue : data-lang, sinon celle de la page hôte ; sinon le cadre suit
    // le navigateur du visiteur (Accept-Language).
    var lang = (script.getAttribute("data-lang") || "").trim().toLowerCase().slice(0, 2);
    if (!LANGUES.test(lang)) lang = ((document.documentElement && document.documentElement.lang) || "").toLowerCase().slice(0, 2);
    if (!LANGUES.test(lang)) lang = "";
    var params = [];
    if (COULEUR.test(couleur)) params.push("couleur=" + couleur.replace("#", ""));
    if (lang) params.push("lang=" + lang);
    var src = ORIGINE + "/widget/" + slug + (params.length ? "?" + params.join("&") : "");
    var cadre = document.createElement("iframe");
    cadre.src = src;
    // Sans langue donnée, le titre suit le navigateur, comme le contenu du cadre (rapport 32-5).
    var langNav = ((navigator.language || "") + "").toLowerCase().slice(0, 2);
    cadre.title = TITRES[lang] || TITRES[langNav] || TITRES.fr;
    cadre.loading = "lazy";
    cadre.setAttribute("allow", "payment");
    cadre.style.cssText = "display:block;width:100%;max-width:480px;height:780px;border:0;margin:0 auto;background:transparent;overflow:hidden;";
    //cadre.setAttribute("scrolling", "yes");

    var cible = null;
    var sel = script.getAttribute("data-cible");
    try { if (sel) cible = document.querySelector(sel); } catch (e) { cible = null; }
    if (!cible) cible = document.querySelector('[data-escale-widget="' + slug + '"]:not([data-escale-pose])');
    // Le lien « Réserver en direct » du bloc reste tant que le cadre n'a pas
    // prouvé qu'il s'affiche (rapport 30-3) : sur un site non autorisé, le
    // navigateur refuse le cadre, et le visiteur garde un moyen de réserver.
    var repli = null;
    if (cible) {
      cible.setAttribute("data-escale-pose", "1");
      if (cible.childNodes.length) {
        repli = document.createElement("div");
        while (cible.firstChild) repli.appendChild(cible.firstChild);
      }
      cible.appendChild(cadre);
      if (repli) cible.appendChild(repli);
    } else if (script.parentNode) {
      script.parentNode.insertBefore(cadre, script.nextSibling);
    }
    var entree = { slug: slug, cadre: cadre, repli: repli, vu: false };
    cadres.push(entree);
    // Chargé mais muet : le cadre a été refusé. On le retire, le lien reste.
    cadre.addEventListener("load", function () {
      setTimeout(function () {
        if (entree.vu) return;
        if (cadre.parentNode) cadre.parentNode.removeChild(cadre);
        if (!repli && cible) {
          var a = document.createElement("a");
          a.href = ORIGINE + "/logement/" + slug;
          a.textContent = TITRES[lang] || TITRES[langNav] || TITRES.fr;
          cible.appendChild(a);
        }
      }, 8000);
    });
  }

  window.addEventListener("message", function (e) {
    if (e.origin !== ORIGINE) return;
    var d = e.data;
    if (!d || d.type !== "escale-widget-hauteur" || typeof d.hauteur !== "number") return;
    for (var i = 0; i < cadres.length; i++) {
      if (cadres[i].cadre.contentWindow === e.source) {
        cadres[i].cadre.style.height = Math.max(200, Math.min(2400, Math.round(d.hauteur))) + "px";
        // Le cadre s'affiche : le lien de repli n'est plus utile.
        cadres[i].vu = true;
        if (cadres[i].repli && cadres[i].repli.parentNode) cadres[i].repli.parentNode.removeChild(cadres[i].repli);
        cadres[i].repli = null;
      }
    }
  });

  function tout() {
    var liste = document.querySelectorAll("script[data-logement]");
    for (var i = 0; i < liste.length; i++) poser(liste[i]);
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", tout);
  else tout();
})();
