#!/usr/bin/env bash
# Real Estate MVP Setup Script
# Creates parcel and sales datasets in Ptolemy for real estate workflows.
#
# Usage: PTOLEMY_TOKEN=<token or API key> ./scripts/re-setup.sh [PTOLEMY_URL]
# Default: http://localhost:3000/api/v1
# PTOLEMY_TOKEN needs the editor role. Leave it out when the server runs with auth off.

set -euo pipefail
shopt -s inherit_errexit

API="${1:-http://localhost:3000/api/v1}"

send() {
  local method=$1 path=$2 body=$3 response
  response=$(curl -sS --fail-with-body -X "$method" "$API$path" \
    ${PTOLEMY_TOKEN:+-H "Authorization: Bearer $PTOLEMY_TOKEN"} \
    -H "Content-Type: application/json" \
    -d "$body") || { echo "$method $path: $response" >&2; return 1; }
  printf '%s' "$response"
}

id_in() {
  grep -o '"id":"[^"]*"' | cut -d '"' -f 4
}

# prints the id of the main branch
create_dataset() {
  local name=$1 geometry_type=$2 fields=$3 dataset_id
  dataset_id=$(send POST /datasets \
    "{\"name\": \"$name\", \"geometry_type\": \"$geometry_type\", \"visibility\": \"public\", \"created_by\": \"re-setup\"}" | id_in)
  send PUT "/datasets/$dataset_id/schema" "{\"fields\": $fields}"
  send POST "/datasets/$dataset_id/branches" '{"name": "main", "created_by": "re-setup"}' | id_in
}

echo "=== TileTopia Real Estate MVP Setup ==="
echo "API: $API"
echo

PARCELS_BRANCH=$(create_dataset parcels polygon '[
  {"name": "apn", "field_type": "string", "required": false},
  {"name": "address", "field_type": "string", "required": false},
  {"name": "owner", "field_type": "string", "required": false},
  {"name": "area_sqft", "field_type": "float", "required": false},
  {"name": "zoning", "field_type": "string", "required": false},
  {"name": "land_use", "field_type": "string", "required": false},
  {"name": "assessed_value", "field_type": "float", "required": false},
  {"name": "market_value", "field_type": "float", "required": false},
  {"name": "year_built", "field_type": "integer", "required": false},
  {"name": "building_sqft", "field_type": "float", "required": false},
  {"name": "flood_zone", "field_type": "string", "required": false},
  {"name": "tax_rate", "field_type": "float", "required": false}
]')
echo "parcels, main branch: $PARCELS_BRANCH"

SALES_BRANCH=$(create_dataset sales point '[
  {"name": "address", "field_type": "string", "required": false},
  {"name": "sale_date", "field_type": "string", "required": false},
  {"name": "sale_price", "field_type": "float", "required": false},
  {"name": "sqft", "field_type": "float", "required": false},
  {"name": "bedrooms", "field_type": "integer", "required": false},
  {"name": "bathrooms", "field_type": "float", "required": false},
  {"name": "year_built", "field_type": "integer", "required": false},
  {"name": "apn", "field_type": "string", "required": false},
  {"name": "buyer", "field_type": "string", "required": false},
  {"name": "seller", "field_type": "string", "required": false}
]')
echo "sales, main branch: $SALES_BRANCH"

ZONING_BRANCH=$(create_dataset zoning polygon '[
  {"name": "zone_code", "field_type": "string", "required": false},
  {"name": "zone_name", "field_type": "string", "required": false},
  {"name": "description", "field_type": "string", "required": false},
  {"name": "max_height_ft", "field_type": "float", "required": false},
  {"name": "max_density", "field_type": "float", "required": false},
  {"name": "min_lot_size", "field_type": "float", "required": false},
  {"name": "allowed_uses", "field_type": "string", "required": false}
]')
echo "zoning, main branch: $ZONING_BRANCH"

echo
echo "Import GeoJSON, a shapefile or a GeoPackage into each branch:"
echo "  ptolemy import --branch $PARCELS_BRANCH --author you parcels.shp"
echo "  ptolemy import --branch $SALES_BRANCH --author you sales.geojson"
echo "  ptolemy import --branch $ZONING_BRANCH --author you zoning.geojson"
echo
echo "Download the files from your county assessor's open data portal."
