-- `...` leaves `arg` nil even when nothing else is left of it.
function f(...) local x = 1, ... return arg end
function g(...) if false then print(...) end return arg end
function h(...) return arg.n end
