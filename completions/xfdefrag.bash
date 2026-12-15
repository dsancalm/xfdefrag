# bash completion for xfdefrag

_xfdefrag()
{
	local cur prev words cword
	cur="${COMP_WORDS[COMP_CWORD]}"
	prev="${COMP_WORDS[COMP_CWORD-1]}"

	local cmds="list check analyze status map defrag run copy recover"
	local opts="-f --file -n --dry-run -y --yes -c --consolidate -v --verbose -q --quiet
		--map --no-map --keep-chains --no-verify --no-remount --partition
		--force --overwrite --journal-dir --all --json --fd -h --help -V --version"

	case "$prev" in
	--journal-dir)
		COMPREPLY=( $(compgen -d -- "$cur") )
		return 0
		;;
	-f|--file)
		COMPREPLY=( $(compgen -f -- "$cur") )
		return 0
		;;
	--partition|--fd)
		return 0
		;;
	esac

	if [[ "$cur" == -* ]]; then
		COMPREPLY=( $(compgen -W "$opts" -- "$cur") )
		return 0
	fi

	if [[ $COMP_CWORD -eq 1 ]]; then
		COMPREPLY=( $(compgen -W "$cmds" -- "$cur") $(compgen -f -- "$cur") )
		return 0
	fi

	COMPREPLY=( $(compgen -f -- "$cur") )
}

complete -F _xfdefrag xfdefrag
