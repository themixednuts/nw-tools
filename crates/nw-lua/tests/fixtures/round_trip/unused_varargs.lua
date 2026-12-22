f = function(...)
	do
		local l1 = ...
	end
	local l1 = 1
	return arg
end
g = function(...)
	if false then
		print(...)
	end
	return arg
end
h = function(...)
	return arg.n
end
