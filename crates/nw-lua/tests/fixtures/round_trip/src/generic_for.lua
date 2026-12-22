for k, v in next, t do
  if not v then
    for i = #v, 1, -1 do if v[i] == k then break end end
  elseif k then return v end
end
