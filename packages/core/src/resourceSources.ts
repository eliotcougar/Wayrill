const iranianRelease = 'https://github.com/FDeghy/Iran-v2ray-rules/releases/latest/download';
const previousIranianRelease =
  'https://github.com/Chocolate4U/Iran-v2ray-rules/releases/latest/download';

export const iranianResourceProvider = {
  name: 'FDeghy · Iranian rules',
  geoip: `${iranianRelease}/geoip.dat`,
  geosite: `${iranianRelease}/geosite.dat`,
};

export function currentResourceUrl(url: string): string {
  if (url === `${previousIranianRelease}/geoip.dat`) return iranianResourceProvider.geoip;
  if (url === `${previousIranianRelease}/geosite.dat`) return iranianResourceProvider.geosite;
  return url;
}
