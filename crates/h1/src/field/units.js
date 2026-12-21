'use strict';
const DrawUnits = {};
// units drawing lives here (M3); no-op stub so render() boots from M2 on
window.Draw = window.Draw || {};
if (!window.Draw.units) window.Draw.units = () => {};