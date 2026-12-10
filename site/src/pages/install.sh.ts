import script from '../../../scripts/install/install.sh?raw';

// The same script as scripts/install/install.sh, served by the site too.
export function GET() {
  return new Response(script, { headers: { 'Content-Type': 'text/x-shellscript; charset=utf-8' } });
}
