// The third-party notices that gui/third-party.ts writes at build time,
// as the JSON of a ThirdParty.
declare module 'virtual:third-party' {
	export interface Group {
		/** the packages that ship this text, "name version" */
		names: string[];
		text: string;
	}
	export interface ThirdParty {
		groups: Group[];
		/** packages that ship no licence file: name, SPDX expression, source */
		bare: string[];
	}
	const json: string;
	export default json;
}
