import script from '../../../scripts/install/install.ps1?raw';

// The same script as scripts/install/install.ps1, served by the site too.
export function GET() {
  return new Response(script, { headers: { 'Content-Type': 'text/plain; charset=utf-8' } });
}
