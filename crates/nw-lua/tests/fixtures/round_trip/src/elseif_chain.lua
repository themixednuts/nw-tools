local k = ...
if k == 1 then a()
elseif k == 2 and x or y then b()
elseif not (k ~= 3) then
  if z then c() end
else d() end
e()
